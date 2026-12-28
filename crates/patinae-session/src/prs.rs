//! Native PRS session format: MessagePack + gzip.

use std::fs::File;
#[cfg(test)]
use std::io::Cursor;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use patinae_scene::Session;
use rmpv::Value;
use serde::{Deserialize, Serialize};

mod de;
mod dynamic;
mod early;
mod legacy_colors;
mod positional;
#[cfg(not(target_arch = "wasm32"))]
mod save;
mod value_de;

#[cfg(not(target_arch = "wasm32"))]
pub use save::{create_verified_prs, save_prs};

/// Current native PRS document format version.
///
/// Version 9 identifies extensible records by their string field names.
pub const PRS_FORMAT_VERSION: u32 = 9;

/// Format version assigned to legacy raw [`Session`] files.
pub const PRS_LEGACY_FORMAT_VERSION: u32 = 1;

/// Native PRS producer name.
pub const PRS_PRODUCER: &str = "patinae";

/// Native PRS producer crate version.
pub const PRS_PRODUCER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// A loaded PRS document plus its format metadata.
#[derive(Serialize, Deserialize)]
pub struct PrsDocument {
    /// PRS envelope format version.
    pub prs_format_version: u32,
    /// Producer name. Missing for legacy raw `Session` files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer: Option<String>,
    /// Producer version. Missing for legacy raw `Session` files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer_version: Option<String>,
    /// Scene session payload.
    #[serde(serialize_with = "Session::serialize_document")]
    pub session: Session,
    #[serde(skip)]
    skipped_fields: bool,
}

impl std::fmt::Debug for PrsDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrsDocument")
            .field("prs_format_version", &self.prs_format_version)
            .field("producer", &self.producer)
            .field("producer_version", &self.producer_version)
            .field("session", &"<Session>")
            .finish()
    }
}

impl PrsDocument {
    /// Return user-facing PRS compatibility warnings.
    pub fn warning_messages(&self) -> Vec<String> {
        prs_document_warning_messages(self)
    }

    fn legacy(session: Session) -> Self {
        Self {
            prs_format_version: PRS_LEGACY_FORMAT_VERSION,
            producer: None,
            producer_version: None,
            skipped_fields: false,
            session,
        }
    }
}

#[derive(Serialize)]
struct PrsDocumentRef<'a> {
    prs_format_version: u32,
    producer: &'static str,
    producer_version: &'static str,
    #[serde(serialize_with = "Session::serialize_document")]
    session: &'a Session,
}

/// Errors for PRS save/load operations.
#[derive(Debug, thiserror::Error)]
pub enum PrsError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serialize(#[from] rmp_serde::encode::Error),

    #[error("deserialization error: {0}")]
    Deserialize(#[from] rmp_serde::decode::Error),

    #[error("invalid PRS data: {0}")]
    InvalidData(String),
}

/// Browser hosts export through [`write_prs`] instead of a local file.
#[cfg(target_arch = "wasm32")]
pub fn save_prs(_session: &Session, _path: &Path) -> Result<(), PrsError> {
    Err(PrsError::Io(std::io::ErrorKind::Unsupported.into()))
}

/// Write a compressed PRS session to a stream.
///
/// # Errors
/// Returns serialization, compression, or output errors.
pub fn write_prs(session: &Session, output: impl Write) -> Result<(), PrsError> {
    let document = PrsDocumentRef {
        prs_format_version: PRS_FORMAT_VERSION,
        producer: PRS_PRODUCER,
        producer_version: PRS_PRODUCER_VERSION,
        session,
    };
    // Buffer the small MessagePack writes before compression.
    let encoder = GzEncoder::new(output, Compression::default());
    let mut writer = BufWriter::new(encoder);
    document.serialize(&mut rmp_serde::Serializer::new(&mut writer).with_struct_map())?;
    writer.flush()?;
    let encoder = writer.into_inner().map_err(|error| error.into_error())?;
    encoder.finish()?.flush()?;
    Ok(())
}

/// Load a session from a `.prs` file (MessagePack + gzip).
pub fn load_prs(path: &Path) -> Result<Session, PrsError> {
    let document = load_prs_document(path)?;
    log_prs_document_warnings(&document);
    Ok(document.session)
}

/// Load a `.prs` file together with PRS format and producer metadata.
pub fn load_prs_document(path: &Path) -> Result<PrsDocument, PrsError> {
    let mut gzip = GzDecoder::new(File::open(path)?);
    let mut input = BufReader::new(&mut gzip as &mut dyn Read);
    // The writer puts the version first. Only an unusually late version
    // requires probing beyond the first buffer and restarting gzip.
    let version = match de::version(input.fill_buf()?) {
        Ok(version) => version,
        Err(_) => {
            let version = de::version(&mut input)?;
            let mut file = gzip.into_inner();
            file.rewind()?;
            gzip = GzDecoder::new(file);
            input = BufReader::new(&mut gzip);
            version
        }
    };
    read_document(input, version)
}

/// Decode an uncompressed PRS document from MessagePack bytes.
///
/// Both current PRS envelopes and legacy raw [`Session`] payloads are accepted.
///
/// # Errors
///
/// Returns [`PrsError::InvalidData`] for malformed affected schemas and
/// [`PrsError::Deserialize`] when a validated payload cannot be decoded as a
/// current PRS document or legacy raw session.
pub fn decode_prs_document(bytes: impl AsRef<[u8]>) -> Result<PrsDocument, PrsError> {
    let mut bytes = bytes.as_ref();
    let version = de::version(bytes)?;
    read_document(BufReader::new(&mut bytes), version)
}

// Erase the source below the buffer. This shares one decoder for files and
// byte slices without a virtual call for each MessagePack marker.
fn read_document(
    mut input: BufReader<&mut dyn Read>,
    version: Option<u64>,
) -> Result<PrsDocument, PrsError> {
    check_version(version)?;
    let (mut document, context) = if version == Some(u64::from(PRS_FORMAT_VERSION)) {
        let context = de::ReadContext {
            document: true,
            named_only: true,
            ..Default::default()
        };
        let mut decoder = rmp_serde::Deserializer::new(&mut input);
        let mut document = PrsDocument::deserialize(de::Reader(&mut decoder, &context))
            .map_err(|e| context.error(e))?;
        check_end(input)?;
        validate_document(&mut document.session)?;
        (document, context)
    } else {
        let mut staged = stage_prs_payload(input)?;
        staged.context.document = true;
        let reader = value_de::Deserializer::prs(&staged.root, &staged.context);
        let document = if staged.version.is_some() {
            PrsDocument::deserialize(reader)
        } else {
            Session::deserialize(reader).map(PrsDocument::legacy)
        }
        .map_err(|e| staged.context.error(e))?;
        (document, staged.context)
    };
    document.session.registry.dynamic_settings = dynamic::take_dynamic_settings(&context);
    document.skipped_fields = context.skipped.get();
    Ok(document)
}

impl de::ReadContext {
    // These omissions used to be diagnosed during tree validation. Serde
    // remains responsible for deciding whether a field is required.
    fn record_error(&self, record: &str, message: &str) {
        let Some(field) = message
            .strip_prefix("missing field `")
            .and_then(|s| s.strip_suffix('`'))
        else {
            return;
        };
        let owner = match (record, field) {
            ("PrsDocument", "session") => {
                self.invalid
                    .set(Some(invalid("PRS document has no Session payload")));
                return;
            }
            ("SessionProxy", "registry") => "Session",
            ("MeasurementObjectSnapshotWire", "entries") => "MeasurementObjectSnapshot",
            ("ObjectRegistrySnapshot", "molecules")
            | ("ObjectMolecule", "atoms")
            | ("MoleculeObjectSnapshot", "molecule" | "state")
            | ("MeasurementEntity", "anchors")
            | ("LabelObjectSnapshot", "entities")
            | ("LabelEntity", "anchor")
            | ("AtomAnchor", "object_name" | "atom_index") => record,
            _ => return,
        };
        self.invalid
            .set(Some(invalid(format!("{owner} has no field {field}"))));
    }

    fn error(&self, error: rmp_serde::decode::Error) -> PrsError {
        if let Some(invalid) = self.invalid.take() {
            return invalid;
        }
        // A read failure outside a field or sequence keeps its original
        // Deserialize diagnostic, e.g. a truncated top-level key.
        if self.nested_io.get() {
            return invalid_decode(error);
        }
        // Session validates instance tables before rebuilding the registry. Serde
        // erases the MolError type, leaving its display text at the session level.
        if let rmp_serde::decode::Error::Syntax(message) = &error {
            if let Some(reason) = message.strip_prefix("session: Parse error: ") {
                return invalid(format!("invalid instance table: Parse error: {reason}"));
            }
        }
        error.into()
    }
}

/// Decode an uncompressed raw session snapshot, including historical positional layouts.
///
/// # Errors
/// Returns an error for a PRS envelope or invalid session data.
pub fn decode_session_snapshot(bytes: &[u8]) -> Result<Session, PrsError> {
    stage_snapshot(bytes)?.into_session()
}

fn stage_snapshot(bytes: &[u8]) -> Result<StagedPayload, PrsError> {
    let staged = stage_prs_payload(bytes)?;
    if staged.version.is_some() {
        return Err(invalid("expected a raw session snapshot"));
    }
    Ok(staged)
}

/// Decode an edit made against an existing session. A complete replacement
/// uses [`decode_session_snapshot`] instead and inherits nothing.
///
/// # Errors
/// Returns an error for an invalid or positional edit.
pub fn decode_session_edit(
    bytes: &[u8],
    current: &Session,
    surviving_objects: &std::collections::BTreeMap<String, String>,
) -> Result<Session, PrsError> {
    let mut staged = stage_snapshot(bytes)?;
    staged.context.named_only = true;
    // Fill gaps before Serde supplies defaults or applies settings-dependent
    // constraints (e.g. the limit on recent picks). Never re-encode the scene.
    let Value::Map(root) = &mut staged.root else {
        return Err(invalid("expected a named session edit"));
    };
    let (mut settings, mut registry) = (None, None);
    for (key, value) in root {
        match key.as_str() {
            Some("settings") => settings = Some(value),
            Some("registry") => registry = Some(value),
            _ => {}
        }
    }
    let settings = settings.ok_or_else(|| invalid("session edit omits settings"))?;
    // Serde accepts historical names. Canonicalize first so filling a missing
    // key cannot introduce a second spelling of an existing field.
    normalize_setting_keys(settings, None);
    if !surviving_objects.is_empty() {
        let originals: ahash::AHashMap<_, _> = surviving_objects
            .iter()
            .filter_map(|(old, new)| Some((new.as_str(), current.registry.get(old)?.overrides()?)))
            .collect();
        let registry = registry.ok_or_else(|| invalid("session edit omits registry"))?;
        for kind in ["molecules", "maps"] {
            let Some(Value::Array(objects)) = named_field_mut(registry, kind) else {
                continue;
            };
            for entry in objects {
                let Value::Array(pair) = entry else { continue };
                let [name, object] = pair.as_mut_slice() else {
                    continue;
                };
                let Some(previous) = name.as_str().and_then(|n| originals.get(n)) else {
                    continue;
                };
                let mut prior = settings_tree(previous)?;
                let Some(overrides) = named_field_mut(object, "overrides") else {
                    if let Value::Map(fields) = object {
                        fields.push(("overrides".into(), prior));
                    }
                    continue;
                };
                if overrides.is_nil() {
                    // Clearing the container only clears fields known to the
                    // sender. The global groups declare those same keys.
                    if keep_unknown_overrides(&mut prior, settings) {
                        *overrides = prior;
                    }
                } else {
                    inherit_missing_fields(overrides, prior);
                }
            }
        }
    }
    inherit_missing_fields(settings, settings_tree(&current.settings)?);
    staged.into_session()
}

fn normalize_setting_keys(record: &mut Value, group: Option<&str>) {
    let Value::Map(fields) = record else { return };
    let aliases = patinae_settings::Settings::stored_aliases(group);
    if group.is_some() && aliases.is_empty() {
        return;
    }
    for (key, value) in fields {
        if let Some((_, name)) = aliases.iter().find(|(old, _)| Some(*old) == key.as_str()) {
            *key = Value::from(*name);
        }
        if group.is_none() {
            if let Some(name) = key.as_str() {
                normalize_setting_keys(value, Some(name));
            }
        }
    }
}

fn settings_tree(settings: &impl Serialize) -> Result<Value, PrsError> {
    let bytes = rmp_serde::to_vec_named(settings)?;
    rmpv::decode::read_value(&mut bytes.as_slice()).map_err(|e| invalid(e.to_string()))
}

// Only missing keys inherit. An explicit default or nil is a real edit.
fn inherit_missing_fields(edit: &mut Value, previous: Value) {
    let (Value::Map(target), Value::Map(fields)) = (edit, previous) else {
        return;
    };
    for (key, value) in fields {
        match target.iter_mut().find(|(k, _)| k == &key) {
            Some((_, child)) => inherit_missing_fields(child, value),
            None => target.push((key, value)),
        }
    }
}

fn keep_unknown_overrides(previous: &mut Value, known: &Value) -> bool {
    let Value::Map(fields) = previous else {
        return false;
    };
    fields.retain_mut(|(key, value)| {
        let supported = known.as_map().and_then(|map| map_value(map, key.as_str()?));
        if value.is_map() {
            keep_unknown_overrides(value, supported.unwrap_or(&Value::Nil))
        } else {
            supported.is_none() && !value.is_nil()
        }
    });
    !fields.is_empty()
}

const REGISTRY_MOLECULES_INDEX: usize = 0;
const REGISTRY_MEASUREMENTS_INDEX: usize = 9;
const REGISTRY_LABELS_INDEX: usize = 10;
const MOLECULE_DATA_INDEX: usize = 0;
const INVALID_ATOM_INDEX: u64 = u32::MAX as u64;

struct StagedPayload {
    root: Value,
    version: Option<u64>,
    context: de::ReadContext,
}

impl StagedPayload {
    fn into_session(self) -> Result<Session, PrsError> {
        let mut session =
            Session::deserialize(value_de::Deserializer::prs(&self.root, &self.context))
                .map_err(|e| self.context.error(e))?;
        session.registry.dynamic_settings = dynamic::take_dynamic_settings(&self.context);
        Ok(session)
    }
}

fn invalid_messagepack(error: impl std::fmt::Display) -> PrsError {
    invalid(format!("invalid MessagePack: {error}"))
}

fn invalid_decode(error: rmp_serde::decode::Error) -> PrsError {
    use rmp_serde::decode::Error;
    match error {
        Error::InvalidMarkerRead(e) => {
            invalid_messagepack(rmpv::decode::Error::InvalidMarkerRead(e))
        }
        Error::InvalidDataRead(e) => invalid_messagepack(rmpv::decode::Error::InvalidDataRead(e)),
        other => invalid_messagepack(other),
    }
}

fn check_end(mut input: impl Read) -> Result<(), PrsError> {
    // Read through the gzip trailer, including its CRC, even on an exact fit.
    let trailing = io::copy(&mut input, &mut io::sink())?;
    if trailing != 0 {
        return Err(invalid(format!(
            "MessagePack contains {trailing} trailing bytes"
        )));
    }
    Ok(())
}

fn check_version(version: Option<u64>) -> Result<(), PrsError> {
    if let Some(version) = version.filter(|v| !(1..=u64::from(PRS_FORMAT_VERSION)).contains(v)) {
        return Err(invalid(format!("unsupported PRS format version {version}")));
    }
    Ok(())
}

fn stage_prs_payload(mut input: impl Read) -> Result<StagedPayload, PrsError> {
    let mut root = rmpv::decode::read_value(&mut input).map_err(invalid_messagepack)?;
    check_end(input)?;

    let (version, _) = session_value(&root)?;
    check_version(version)?;
    let mut context = de::ReadContext {
        named_only: version == Some(9),
        ..Default::default()
    };
    if !context.named_only {
        context.epoch = early::migrate(&mut root)?;
        if let Some(settings) =
            optional_struct_field_mut(session_value_mut(&mut root)?, "settings", 6)
        {
            migrate_positional_settings_layout(settings)?;
        }
        legacy_colors::migrate(&mut root)?;
    }
    let (format_version, session) = session_value(&root)?;
    let registry = struct_field(session, "registry", 0, "Session")?;
    validate_registry(registry, format_version)?;

    Ok(StagedPayload {
        root,
        version,
        context,
    })
}

fn migrate_positional_settings_layout(settings: &mut Value) -> Result<(), PrsError> {
    let Value::Array(fields) = settings else {
        return Ok(());
    };
    if fields.len() == 17 {
        fields.insert(7, Value::Map(Vec::new()));
        return Ok(());
    }
    if fields.len() != 18 {
        return Ok(());
    }
    let old_layout = fields
        .get(7)
        .and_then(Value::as_array)
        .is_some_and(|object| object.len() == 1);
    if !old_layout {
        return Ok(());
    }

    let old_measurement = fields
        .pop()
        .ok_or_else(|| invalid("old positional Settings omit measurement"))?;
    let Value::Array(mut values) = old_measurement else {
        return Err(invalid("expected positional MeasurementSettings"));
    };
    if values.len() != 17 {
        return Err(invalid(format!(
            "legacy MeasurementSettings has {} fields; expected 17",
            values.len()
        )));
    }
    // This layout stored an obsolete field in slot 3, before
    // label_size was introduced. The remaining fields form the v8 prefix.
    values.remove(3);
    fields.insert(7, Value::Array(values));
    Ok(())
}

fn session_value(root: &Value) -> Result<(Option<u64>, &Value), PrsError> {
    match root {
        Value::Map(fields) => {
            if map_value(fields, "prs_format_version").is_some()
                || map_value(fields, "session").is_some()
            {
                let session = map_value(fields, "session")
                    .ok_or_else(|| invalid("PRS document has no Session payload"))?;
                let format_version = map_value(fields, "prs_format_version")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| invalid("PRS document has no integer format version"))?;
                Ok((Some(format_version), session))
            } else if map_value(fields, "registry").is_some() {
                Ok((None, root))
            } else {
                Err(invalid("named MessagePack root has no Session payload"))
            }
        }
        Value::Array(fields) => {
            if fields.len() == 4 && fields.first().and_then(Value::as_u64).is_some() {
                Ok((fields[0].as_u64(), &fields[3]))
            } else {
                Ok((None, root))
            }
        }
        _ => Err(invalid(
            "MessagePack root is neither a document nor a Session",
        )),
    }
}

fn session_value_mut(root: &mut Value) -> Result<&mut Value, PrsError> {
    enum Location {
        Root,
        Map(usize),
        Array(usize),
    }

    let location = match &*root {
        Value::Map(fields) => fields
            .iter()
            .position(|(key, _)| key.as_str() == Some("session"))
            .map(Location::Map)
            .or_else(|| {
                fields
                    .iter()
                    .any(|(key, _)| key.as_str() == Some("registry"))
                    .then_some(Location::Root)
            })
            .ok_or_else(|| invalid("named MessagePack root has no Session payload"))?,
        Value::Array(fields)
            if fields.len() == 4 && fields.first().and_then(Value::as_u64).is_some() =>
        {
            Location::Array(3)
        }
        Value::Array(_) => Location::Root,
        _ => {
            return Err(invalid(
                "MessagePack root is neither a document nor a Session",
            ))
        }
    };
    match location {
        Location::Root => Ok(root),
        Location::Map(index) => {
            let Value::Map(fields) = root else {
                unreachable!("location was derived from a map")
            };
            Ok(&mut fields[index].1)
        }
        Location::Array(index) => {
            let Value::Array(fields) = root else {
                unreachable!("location was derived from an array")
            };
            Ok(&mut fields[index])
        }
    }
}

fn validate_document(session: &mut Session) -> Result<(), PrsError> {
    // Session already checks instance tables against the typed source atom
    // counts before reconstructing the registry.
    let registry = &mut session.registry;
    // The render order is user data. An omitted annotation still needs
    // validation, even though names() does not expose it.
    let mut annotations: std::collections::BTreeSet<_> = registry
        .iter_mut()
        .filter(|o| {
            matches!(
                o.object_type(),
                patinae_scene::ObjectType::Measurement | patinae_scene::ObjectType::Label
            )
        })
        .map(|o| o.name().to_owned())
        .collect();
    if annotations.is_empty() {
        return Ok(());
    }
    for name in registry.names() {
        annotations.remove(name);
    }
    let names = || {
        registry
            .names()
            .chain(annotations.iter().map(String::as_str))
    };
    for (index, (name, object)) in names()
        .filter_map(|name| Some((name, registry.get_measurement(name)?)))
        .enumerate()
    {
        if name.is_empty() {
            return Err(invalid(format!(
                "invalid measurement owner pair at index {index}"
            )));
        }
        for (entry, entity) in object.entries().iter().enumerate() {
            for (anchor, value) in entity.anchors.iter().enumerate() {
                validate_typed_anchor(value, format_args!("measurement {index}/{entry}/{anchor}"))?;
            }
        }
    }
    for (index, (name, object)) in names()
        .filter_map(|name| Some((name, registry.get_label(name)?)))
        .enumerate()
    {
        if name.is_empty() {
            return Err(invalid(format!(
                "invalid label owner pair at index {index}"
            )));
        }
        for (entry, entity) in object.entities().iter().enumerate() {
            validate_typed_anchor(entity.anchor(), format_args!("label {index}/{entry}"))?;
        }
    }
    Ok(())
}

fn validate_typed_anchor(
    anchor: &patinae_scene::AtomAnchor,
    label: std::fmt::Arguments<'_>,
) -> Result<(), PrsError> {
    validate_anchor_fields(
        Some(&anchor.object_name),
        Some(anchor.atom_index.0.into()),
        anchor.instance.map(u64::from),
        label,
    )
}

fn validate_registry(registry: &Value, format_version: Option<u64>) -> Result<(), PrsError> {
    let field_count = struct_field_count(registry, "ObjectRegistrySnapshot")?;
    let named_format = matches!(format_version, None | Some(9));
    let valid_arity = match format_version {
        Some(9) => registry.is_map(),
        Some(3..=8) => field_count == 11,
        Some(2) => matches!(field_count, 8 | 9),
        Some(1) => (7..=9).contains(&field_count),
        Some(version) => return Err(invalid(format!("unsupported PRS format version {version}"))),
        None => registry.is_map() || (7..=11).contains(&field_count),
    };
    if !valid_arity {
        return Err(invalid(format!(
            "unsupported ObjectRegistrySnapshot field count {field_count}"
        )));
    }
    validate_named_fields(
        named_format,
        registry,
        &[
            "molecules",
            "groups",
            "maps",
            "render_order",
            "object_states",
            "render_ids",
            "next_render_id",
            "next_id",
            "generation",
            "measurements",
            "labels",
        ],
        &[
            "molecules",
            "groups",
            "render_order",
            "object_states",
            "next_id",
            "generation",
        ],
        "ObjectRegistrySnapshot",
    )?;

    let molecules = struct_field(
        registry,
        "molecules",
        REGISTRY_MOLECULES_INDEX,
        "ObjectRegistrySnapshot",
    )?;
    validate_molecules(molecules, named_format)?;

    if let Some(measurements) =
        optional_struct_field(registry, "measurements", REGISTRY_MEASUREMENTS_INDEX)
    {
        validate_measurements(measurements, named_format)?;
    }
    if let Some(labels) = optional_struct_field(registry, "labels", REGISTRY_LABELS_INDEX) {
        validate_labels(labels, named_format)?;
    }
    Ok(())
}

fn validate_molecules(molecules: &Value, named_format: bool) -> Result<(), PrsError> {
    for (index, owner) in value_array(molecules, "registry molecules")?
        .iter()
        .enumerate()
    {
        let pair = value_array(owner, "molecule owner pair")?;
        if pair.len() != 2 || pair[0].as_str().is_none() {
            return Err(invalid(format!(
                "invalid molecule owner pair at index {index}"
            )));
        }
        validate_struct_arity(&pair[1], &[5], "MoleculeObjectSnapshot")?;
        validate_named_fields(
            named_format,
            &pair[1],
            &[
                "molecule",
                "state",
                "display_state",
                "overrides",
                "surface_quality",
            ],
            &[
                "molecule",
                "state",
                "display_state",
                "overrides",
                "surface_quality",
            ],
            "MoleculeObjectSnapshot",
        )?;
        let molecule = struct_field(
            &pair[1],
            "molecule",
            MOLECULE_DATA_INDEX,
            "MoleculeObjectSnapshot",
        )?;
        validate_struct_arity(molecule, &[10, 11, 12], "ObjectMolecule")?;
        validate_named_fields(
            named_format,
            molecule,
            &[
                "atoms",
                "bonds",
                "coord_sets",
                "name",
                "title",
                "current_state",
                "discrete",
                "settings",
                "unique_settings",
                "symmetry",
                "assembly",
                "entities",
            ],
            &[
                "atoms",
                "bonds",
                "coord_sets",
                "name",
                "title",
                "current_state",
                "discrete",
                "settings",
                "unique_settings",
                "symmetry",
            ],
            "ObjectMolecule",
        )?;
        let atoms = value_array(
            struct_field(molecule, "atoms", 0, "ObjectMolecule")?,
            "molecule atoms",
        )?;
        let state = struct_field(&pair[1], "state", 1, "MoleculeObjectSnapshot")?;
        validate_instance_state(state, atoms.len())?;
    }
    Ok(())
}

fn validate_measurements(measurements: &Value, named_format: bool) -> Result<(), PrsError> {
    for (owner_index, owner) in value_array(measurements, "measurement owners")?
        .iter()
        .enumerate()
    {
        let pair = owner_pair(owner, "measurement", owner_index)?;
        let snapshot = &pair[1];
        validate_struct_arity(snapshot, &[5, 6], "MeasurementObjectSnapshot")?;
        validate_named_fields(
            named_format,
            snapshot,
            &[
                "kind",
                "entries",
                "state",
                "color_explicit",
                "revisions",
                "presentation",
            ],
            &["kind", "entries", "state"],
            "MeasurementObjectSnapshot",
        )?;
        let entries = struct_field(snapshot, "entries", 1, "MeasurementObjectSnapshot")?;
        for (entity_index, entity) in value_array(entries, "measurement entities")?
            .iter()
            .enumerate()
        {
            validate_struct_arity(entity, &[1, 2, 3], "MeasurementEntity")?;
            validate_named_fields(
                named_format,
                entity,
                &["anchors", "presentation", "label_offset"],
                &["anchors"],
                "MeasurementEntity",
            )?;
            let anchors = struct_field(entity, "anchors", 0, "MeasurementEntity")?;
            for (anchor_index, anchor) in value_array(anchors, "measurement anchors")?
                .iter()
                .enumerate()
            {
                validate_anchor(
                    anchor,
                    &format!("measurement {owner_index}/{entity_index}/{anchor_index}"),
                    named_format,
                )?;
            }
        }
    }
    Ok(())
}

fn validate_labels(labels: &Value, named_format: bool) -> Result<(), PrsError> {
    for (owner_index, owner) in value_array(labels, "label owners")?.iter().enumerate() {
        let pair = owner_pair(owner, "label", owner_index)?;
        let snapshot = &pair[1];
        validate_struct_arity(snapshot, &[4], "LabelObjectSnapshot")?;
        validate_named_fields(
            named_format,
            snapshot,
            &["state", "entities", "presentation", "revisions"],
            &["state", "entities"],
            "LabelObjectSnapshot",
        )?;
        let entities = struct_field(snapshot, "entities", 1, "LabelObjectSnapshot")?;
        for (entity_index, entity) in value_array(entities, "label entities")?.iter().enumerate() {
            validate_struct_arity(entity, &[3, 4], "LabelEntity")?;
            validate_named_fields(
                named_format,
                entity,
                &["anchor", "text", "presentation", "label_offset"],
                &["anchor", "text"],
                "LabelEntity",
            )?;
            let anchor = struct_field(entity, "anchor", 0, "LabelEntity")?;
            validate_anchor(
                anchor,
                &format!("label {owner_index}/{entity_index}"),
                named_format,
            )?;
        }
    }
    Ok(())
}

fn validate_anchor(anchor: &Value, label: &str, named_format: bool) -> Result<(), PrsError> {
    validate_struct_arity(anchor, &[2, 3, 4], "AtomAnchor")?;
    validate_named_fields(
        named_format,
        anchor,
        &["object_name", "atom_index", "orphaned", "instance"],
        &["object_name", "atom_index"],
        "AtomAnchor",
    )?;
    validate_anchor_fields(
        struct_field(anchor, "object_name", 0, "AtomAnchor")?.as_str(),
        struct_field(anchor, "atom_index", 1, "AtomAnchor")?.as_u64(),
        optional_struct_field(anchor, "instance", 3)
            .filter(|v| !v.is_nil())
            .map(|v| v.as_u64().unwrap_or(u64::MAX)),
        label,
    )
}

fn validate_anchor_fields(
    object_name: Option<&str>,
    atom_index: Option<u64>,
    instance: Option<u64>,
    label: impl std::fmt::Display,
) -> Result<(), PrsError> {
    if object_name.is_none_or(str::is_empty) {
        return Err(invalid(format!("{label} has an empty source object name")));
    }
    let atom_index =
        atom_index.ok_or_else(|| invalid(format!("{label} has a non-integer atom index")))?;
    if atom_index >= INVALID_ATOM_INDEX {
        return Err(invalid(format!(
            "{label} has invalid atom index {atom_index}"
        )));
    }
    if instance.is_some_and(|copy| copy >= patinae_mol::MAX_INSTANCE_COUNT as u64) {
        return Err(invalid(format!("{label} has invalid instance index")));
    }
    Ok(())
}

fn validate_instance_state(state: &Value, atom_count: usize) -> Result<(), PrsError> {
    let Some(table) = optional_struct_field(state, "instances", 6).filter(|v| !v.is_nil()) else {
        return Ok(());
    };
    let context = de::ReadContext::default();
    let table =
        patinae_mol::InstanceTable::deserialize(value_de::Deserializer::prs(table, &context))
            .map_err(|e| invalid(format!("invalid instance table: {e}")))?;
    table
        .validate(atom_count)
        .map_err(|e| invalid(format!("invalid instance table: {e}")))
}

fn owner_pair<'a>(owner: &'a Value, label: &str, index: usize) -> Result<&'a [Value], PrsError> {
    let pair = value_array(owner, "annotation owner pair")?;
    if pair.len() != 2 || pair[0].as_str().is_none_or(str::is_empty) {
        return Err(invalid(format!(
            "invalid {label} owner pair at index {index}"
        )));
    }
    Ok(pair)
}

fn validate_struct_arity(value: &Value, accepted: &[usize], label: &str) -> Result<(), PrsError> {
    if let Value::Array(fields) = value {
        if !accepted.contains(&fields.len()) {
            return Err(invalid(format!(
                "unsupported {label} field count {}; expected one of {accepted:?}",
                fields.len()
            )));
        }
    }
    Ok(())
}

fn validate_named_fields(
    named_format: bool,
    value: &Value,
    allowed: &[&str],
    required: &[&str],
    label: &str,
) -> Result<(), PrsError> {
    if named_format {
        // Required fields and duplicates are checked by the named record reader.
        return Ok(());
    }
    let Value::Map(fields) = value else {
        return Ok(());
    };
    let mut seen = std::collections::HashSet::with_capacity(fields.len());
    for (key, _) in fields {
        let key = key
            .as_str()
            .ok_or_else(|| invalid(format!("{label} contains a non-string field name")))?;
        if !allowed.contains(&key) {
            return Err(invalid(format!("{label} contains unknown field {key}")));
        }
        if !seen.insert(key) {
            return Err(invalid(format!("{label} repeats field {key}")));
        }
    }
    for required in required {
        if !seen.contains(required) {
            return Err(invalid(format!("{label} omits required field {required}")));
        }
    }
    Ok(())
}

fn struct_field_count(value: &Value, label: &str) -> Result<usize, PrsError> {
    match value {
        Value::Array(fields) => Ok(fields.len()),
        Value::Map(fields) => Ok(fields.len()),
        _ => Err(invalid(format!("{label} is neither an array nor a map"))),
    }
}

fn struct_field<'a>(
    value: &'a Value,
    name: &str,
    index: usize,
    label: &str,
) -> Result<&'a Value, PrsError> {
    match value {
        Value::Array(fields) => fields
            .get(index)
            .ok_or_else(|| invalid(format!("{label} has no field {name}"))),
        Value::Map(fields) => {
            map_value(fields, name).ok_or_else(|| invalid(format!("{label} has no field {name}")))
        }
        _ => Err(invalid(format!("{label} is neither an array nor a map"))),
    }
}

fn optional_struct_field<'a>(value: &'a Value, name: &str, index: usize) -> Option<&'a Value> {
    match value {
        Value::Array(fields) => fields.get(index),
        Value::Map(fields) => map_value(fields, name),
        _ => None,
    }
}

fn optional_struct_field_mut<'a>(
    value: &'a mut Value,
    name: &str,
    index: usize,
) -> Option<&'a mut Value> {
    match value {
        Value::Array(fields) => fields.get_mut(index),
        _ => named_field_mut(value, name),
    }
}

fn named_field_mut<'a>(value: &'a mut Value, name: &str) -> Option<&'a mut Value> {
    let Value::Map(fields) = value else {
        return None;
    };
    fields
        .iter_mut()
        .find(|(key, _)| key.as_str() == Some(name))
        .map(|(_, value)| value)
}

fn value_array<'a>(value: &'a Value, label: &str) -> Result<&'a [Value], PrsError> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(format!("{label} is not an array")))
}

fn map_value<'a>(fields: &'a [(Value, Value)], key: &str) -> Option<&'a Value> {
    fields
        .iter()
        .find(|(candidate, _)| candidate.as_str() == Some(key))
        .map(|(_, value)| value)
}

fn invalid(message: impl Into<String>) -> PrsError {
    PrsError::InvalidData(message.into())
}

fn log_prs_document_warnings(document: &PrsDocument) {
    for warning in document.warning_messages() {
        log::warn!("{}", warning);
    }
}

fn prs_document_warning_messages(document: &PrsDocument) -> Vec<String> {
    let mut warnings = Vec::new();
    if document.skipped_fields {
        warnings.push(
            "Skipped unrecognized PRS fields. Saving this session will omit those fields.".into(),
        );
    }

    if document.prs_format_version == PRS_LEGACY_FORMAT_VERSION
        && document.producer.is_none()
        && document.producer_version.is_none()
    {
        warnings.push(format!(
            "Loaded legacy PRS session (format v{}). Re-save it with this Patinae version to upgrade PRS metadata.",
            PRS_LEGACY_FORMAT_VERSION,
        ));
    }

    let Some(producer_version) = document.producer_version.as_deref() else {
        return warnings;
    };
    if document.producer.as_deref() == Some(PRS_PRODUCER)
        && version_is_newer(producer_version, PRS_PRODUCER_VERSION)
    {
        warnings.push(format!(
            "Loaded PRS session produced by newer Patinae version {}. Current Patinae version is {}; some session data may not be interpreted exactly as saved.",
            producer_version,
            PRS_PRODUCER_VERSION,
        ));
    }

    warnings
}

fn version_is_newer(candidate: &str, current: &str) -> bool {
    match (semver_core(candidate), semver_core(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

fn semver_core(version: &str) -> Option<[u64; 3]> {
    let core = version
        .split_once(['-', '+'])
        .map_or(version, |(core, _)| core);
    let mut parsed = [0; 3];
    let mut parts = core.split('.');

    for slot in &mut parsed {
        let Some(part) = parts.next() else {
            break;
        };
        if part.is_empty() {
            return None;
        }
        *slot = part.parse().ok()?;
    }

    if parts.next().is_some() {
        return None;
    }

    Some(parsed)
}

#[cfg(test)]
fn write_prs_bytes(path: &Path, data: &[u8]) -> Result<(), PrsError> {
    let file = File::create(path)?;
    let mut encoder = GzEncoder::new(file, Compression::default());
    encoder.write_all(data)?;
    encoder.finish()?;
    Ok(())
}

#[cfg(test)]
fn read_prs_bytes(path: &Path) -> Result<Vec<u8>, PrsError> {
    let file = File::open(path)?;
    let mut decoder = GzDecoder::new(file);
    let mut bytes = Vec::new();
    decoder.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
fn saved_tree(session: &Session) -> Value {
    let mut compressed = Vec::new();
    write_prs(session, &mut compressed).unwrap();
    rmpv::decode::read_value(&mut GzDecoder::new(compressed.as_slice())).unwrap()
}

#[cfg(test)]
fn named_entries_at<'a>(mut value: &'a mut Value, path: &[&str]) -> &'a mut Vec<(Value, Value)> {
    for key in path {
        value = tests::test_map_field_mut(value, key);
    }
    let Value::Map(entries) = value else {
        panic!("expected named record at {path:?}")
    };
    entries
}

#[test]
fn document_errors_identify_missing_records_and_fields() {
    use patinae_scene::{AtomAnchor, LabelEntity, LabelObject};

    let mut session = tests::instanced_session();
    session.registry.add(LabelObject::with_entities(
        "labels",
        vec![LabelEntity::new(
            AtomAnchor::new("mol", patinae_mol::AtomIndex(0)),
            "CA",
        )],
    ));
    let document = saved_tree(&session);
    let omit = |path: &str, field: &str| {
        let mut tree = document.clone();
        let mut record = &mut tree;
        for key in path.split_terminator('.') {
            record = match record {
                Value::Array(values) => &mut values[key.parse::<usize>().unwrap()],
                _ => tests::test_map_field_mut(record, key),
            };
        }
        named_entries_at(record, &[]).retain(|(key, _)| key.as_str() != Some(field));
        decode_prs_document(tests::encode_test_value(&tree))
            .unwrap_err()
            .to_string()
    };
    assert_eq!(
        omit("", "session"),
        "invalid PRS data: PRS document has no Session payload"
    );
    let molecule = "session.registry.molecules.0.1";
    let measurement = "session.registry.measurements.0.1";
    let label = "session.registry.labels.0.1";
    let anchor = "session.registry.labels.0.1.entities.0.anchor";
    for (path, field, owner) in [
        ("session", "registry", "Session"),
        ("session.registry", "molecules", "ObjectRegistrySnapshot"),
        (molecule, "molecule", "MoleculeObjectSnapshot"),
        (molecule, "state", "MoleculeObjectSnapshot"),
        (
            "session.registry.molecules.0.1.molecule",
            "atoms",
            "ObjectMolecule",
        ),
        (measurement, "entries", "MeasurementObjectSnapshot"),
        (
            "session.registry.measurements.0.1.entries.0",
            "anchors",
            "MeasurementEntity",
        ),
        (label, "entities", "LabelObjectSnapshot"),
        (
            "session.registry.labels.0.1.entities.0",
            "anchor",
            "LabelEntity",
        ),
        (anchor, "object_name", "AtomAnchor"),
        (anchor, "atom_index", "AtomAnchor"),
    ] {
        assert_eq!(
            omit(path, field),
            format!("invalid PRS data: {owner} has no field {field}")
        );
    }
    assert_eq!(
        omit("session.registry", "render_order"),
        "deserialization error: session: registry: missing field `render_order`"
    );
}

#[test]
fn document_errors_distinguish_truncated_keys_markers_and_data() {
    // The version probe stops before the second key. The molecule name is
    // nested inside both records and sequences, which add paths to errors.
    let mut bytes = b"\x82\xb2prs_format_version\x09".to_vec();
    let error = |bytes: &[u8]| decode_prs_document(bytes).unwrap_err().to_string();
    assert_eq!(
        error(&bytes),
        "deserialization error: IO error while reading marker: failed to fill whole buffer"
    );
    bytes.extend(b"\xa7session\x81");
    let marker = "invalid PRS data: invalid MessagePack: I/O error while reading marker byte: failed to fill whole buffer";
    let mut dynamic = bytes.clone();
    dynamic.extend(b"\xb0dynamic_settings");
    assert_eq!(error(&dynamic), marker);
    dynamic.extend(b"\x81\xa1x\x81\xa6global\x81\xa1v\x81\xa6Float3\x93\x01");
    assert_eq!(
        error(&dynamic),
        "invalid PRS data: dynamic_settings.x.global.\"v\": [1]: IO error while reading marker: failed to fill whole buffer"
    );
    bytes.extend(b"\xa8registry\x81\xa9molecules\x91\x92");
    assert_eq!(error(&bytes), marker);
    bytes.push(0xa1);
    assert_eq!(
        error(&bytes),
        "invalid PRS data: invalid MessagePack: I/O error while reading non-marker bytes: unexpected end of file"
    );
}

#[test]
fn document_errors_report_invalid_instance_groups() {
    use patinae_scene::Object;

    let mut session = selection_session();
    let state = session
        .registry
        .get_molecule_mut("obj")
        .unwrap()
        .state_mut();
    state.instances.as_mut().unwrap().copies[0].group = 1;
    let error = decode_prs_document(tests::encode_test_value(&saved_tree(&session))).unwrap_err();
    assert_eq!(
        error.to_string(),
        "invalid PRS data: invalid instance table: Parse error: invalid instance group"
    );
}

#[test]
fn document_record_diagnostics_include_ignored_keys_and_nested_paths() {
    let mut tree = saved_tree(&Session::new());
    *tests::test_map_field_mut(&mut tree, "producer_version") = "999.1.0".into();
    let ui = named_entries_at(&mut tree, &["session", "settings", "ui"]);
    ui.insert(0, ("theme".into(), Value::Array(vec![Value::Nil])));
    let decode = |tree: &Value| decode_prs_document(tests::encode_test_value(tree));
    let doc = decode(&tree).unwrap();
    assert!(!doc.skipped_fields);
    assert_eq!(
        doc.session.settings.ui.theme,
        patinae_settings::ThemeMode::System
    );
    let ui = named_entries_at(&mut tree, &["session", "settings", "ui"]);
    ui.insert(
        1,
        (
            "future".into(),
            Value::Array(vec![Value::Ext(3, vec![1, 2])]),
        ),
    );
    let doc = decode(&tree).unwrap();
    assert!(doc.skipped_fields);
    assert_eq!(doc.warning_messages(), [
        "Skipped unrecognized PRS fields. Saving this session will omit those fields.".to_owned(),
        format!("Loaded PRS session produced by newer Patinae version 999.1.0. Current Patinae version is {PRS_PRODUCER_VERSION}; some session data may not be interpreted exactly as saved."),
    ]);
    for key in ["theme", "future", "selection_width"] {
        let mut bad = tree.clone();
        named_entries_at(&mut bad, &["session", "settings", "ui"]).push((key.into(), Value::Nil));
        assert_eq!(
            decode(&bad).unwrap_err().to_string(),
            format!(
                "deserialization error: session: settings: ui: UiSettings: duplicate field {key}"
            )
        );
    }
    let settings = tests::test_map_field_mut(session_value_mut(&mut tree).unwrap(), "settings");
    let ui = tests::test_map_field_mut(settings, "ui");
    *tests::test_map_field_mut(ui, "selection_width") = "bad".into();
    assert_eq!(decode(&tree).unwrap_err().to_string(),
        "deserialization error: session: settings: ui: selection_width: expected a MessagePack scalar");
}

#[test]
fn document_versions_preserve_historical_ui_layout_and_color_boundary() {
    let mut tree = saved_tree(&Session::new());
    let settings = tests::test_map_field_mut(session_value_mut(&mut tree).unwrap(), "settings");
    *tests::test_map_field_mut(settings, "ui") = Value::Array(vec![
        "Dark".into(),
        "Residues".into(),
        0.5.into(),
        4.into(),
        3.5.into(),
        true.into(),
        false.into(),
        true.into(),
    ]);
    named_entries_at(&mut tree, &[]).reverse();
    for version in 1..=8 {
        let mut old = tree.clone();
        *tests::test_map_field_mut(&mut old, "prs_format_version") = version.into();
        if version <= 2 {
            named_entries_at(&mut old, &["session", "registry"])
                .retain(|(key, _)| !matches!(key.as_str(), Some("measurements" | "labels")));
        }
        if version <= 6 {
            let settings =
                tests::test_map_field_mut(session_value_mut(&mut old).unwrap(), "settings");
            *tests::test_map_field_mut(tests::test_map_field_mut(settings, "stick"), "color") =
                2.into();
        }
        let doc = decode_prs_document(tests::encode_test_value(&old)).unwrap();
        assert_eq!(doc.prs_format_version, version);
        assert!(doc.warning_messages().is_empty());
        let ui = &doc.session.settings.ui;
        assert_eq!(ui.selection_width, 3.5);
        assert!(ui.transparent_panels && !ui.opaque_background && ui.orthoscopic);
        if version <= 6 {
            assert_eq!(
                doc.session.settings.stick.color,
                patinae_color::ColorValue::palette(2)
            );
        }
    }
    assert_eq!(
        decode_prs_document(tests::encode_test_value(&tree))
            .unwrap_err()
            .to_string(),
        "deserialization error: session: settings: ui: UiSettings: expected a named record"
    );
}

#[test]
fn document_reports_invalid_anchor_and_trailing_bytes() {
    use patinae_scene::{AtomAnchor, LabelEntity, LabelObject};
    let mut session = Session::new();
    session.registry.add(LabelObject::with_entities(
        "labels",
        vec![LabelEntity::new(
            AtomAnchor::new("source", patinae_mol::AtomIndex(u32::MAX)),
            "invalid",
        )],
    ));
    let mut tree = saved_tree(&session);
    let mut bytes = tests::encode_test_value(&tree);
    assert_eq!(
        decode_prs_document(&bytes).unwrap_err().to_string(),
        "invalid PRS data: label 0/0 has invalid atom index 4294967295"
    );
    bytes.extend([0, 1, 2]);
    assert_eq!(
        decode_prs_document(&bytes).unwrap_err().to_string(),
        "invalid PRS data: MessagePack contains 3 trailing bytes"
    );
    let registry = tests::test_map_field_mut(session_value_mut(&mut tree).unwrap(), "registry");
    *tests::test_map_field_mut(registry, "render_order") = Value::Array(Vec::new());
    assert_eq!(
        decode_prs_document(tests::encode_test_value(&tree))
            .unwrap_err()
            .to_string(),
        "invalid PRS data: label 0/0 has invalid atom index 4294967295"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gzip_checks_the_trailer_and_accepts_a_late_version() {
    let mut tree = saved_tree(&Session::new());
    let fields = named_entries_at(&mut tree, &[]);
    fields.reverse();
    fields.insert(0, ("extension".into(), Value::Binary(vec![1; 64 * 1024])));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("late.prs");
    let mut bytes = tests::encode_test_value(&tree);
    write_prs_bytes(&path, &bytes).unwrap();
    let document = load_prs_document(&path).unwrap();
    assert_eq!(document.prs_format_version, 9);
    assert!(document.skipped_fields);

    let mut compressed = std::fs::read(&path).unwrap();
    let crc = compressed.len() - 8;
    compressed[crc] ^= 1;
    std::fs::write(&path, &compressed).unwrap();
    assert!(matches!(load_prs_document(&path), Err(PrsError::Io(_))));
    std::fs::write(&path, &compressed[..crc]).unwrap();
    assert!(matches!(load_prs_document(&path), Err(PrsError::Io(_))));
    bytes.push(0);
    write_prs_bytes(&path, &bytes).unwrap();
    assert_eq!(
        load_prs_document(&path).unwrap_err().to_string(),
        "invalid PRS data: MessagePack contains 1 trailing bytes"
    );
}

#[test]
fn viewer_preferences_are_excluded_only_from_documents() {
    use patinae_settings::ThemeMode;
    let mut scene = Session::new();
    scene.settings.ui.performance_hud = true;
    scene.settings.ui.theme = ThemeMode::Dark;
    scene.settings.ui.transparent_panels = true;
    let mut tree = saved_tree(&scene);
    let ui = named_entries_at(&mut tree, &["session", "settings", "ui"]);
    assert!(!ui
        .iter()
        .any(|(key, _)| matches!(key.as_str(), Some("theme" | "performance_hud"))));

    ui.push(("theme".into(), "Light".into()));
    ui.push(("performance_hud".into(), true.into()));
    let document = decode_prs_document(tests::encode_test_value(&tree)).unwrap();
    assert!(document.warning_messages().is_empty());
    assert_eq!(document.session.settings.ui.theme, ThemeMode::System);
    assert!(!document.session.settings.ui.performance_hud);
    assert!(document.session.settings.ui.transparent_panels);

    // A raw snapshot can be either a legacy file or an SDK message.
    let bytes = rmp_serde::to_vec_named(&scene).unwrap();
    let file = decode_prs_document(&bytes).unwrap();
    assert_eq!(file.session.settings.ui.theme, ThemeMode::System);
    assert!(!file.session.settings.ui.performance_hud);
    let snapshot = decode_session_snapshot(&bytes).unwrap();
    assert_eq!(snapshot.settings.ui.theme, ThemeMode::Dark);
    assert!(snapshot.settings.ui.performance_hud);
}

#[test]
fn unknown_dynamic_value_is_skipped_independently_of_other_settings() {
    use patinae_settings::SettingValue;
    let mut scene = Session::new();
    scene.registry.add(patinae_scene::GroupObject::new("obj"));
    for scope in [None, Some("obj")] {
        scene.registry.dynamic_settings.assign(
            "extension",
            "count",
            scope,
            Some(SettingValue::Int(7)),
        );
    }
    let mut tree = saved_tree(&scene);
    let path = ["session", "dynamic_settings", "extension"];
    for scope in [vec!["global"], vec!["per_object", "obj"]] {
        let path: Vec<_> = path.iter().copied().chain(scope).collect();
        named_entries_at(&mut tree, &path).push((
            "future".into(),
            Value::Map(vec![("Int64".into(), 9.into())]),
        ));
    }
    named_entries_at(&mut tree, &["session", "dynamic_settings"]).push((
        "new-owner".into(),
        Value::Map(vec![(
            "global".into(),
            Value::Map(vec![(
                "large".into(),
                Value::Map(vec![(9.into(), 7.into())]),
            )]),
        )]),
    ));
    let doc = decode_prs_document(tests::encode_test_value(&tree)).unwrap();
    assert_eq!(
        doc.warning_messages()
            .iter()
            .filter(|w| w.contains("omit"))
            .count(),
        1
    );
    let saved = saved_tree(&doc.session);
    let restored = decode_prs_document(tests::encode_test_value(&saved)).unwrap();
    assert!(restored.warning_messages().is_empty());
    assert_eq!(
        restored.session.registry.dynamic_settings,
        scene.registry.dynamic_settings
    );
    named_entries_at(
        &mut tree,
        &["session", "dynamic_settings", "extension", "global"],
    )
    .push((
        "damaged".into(),
        Value::Map(vec![(1.into(), "wrong".into())]),
    ));
    let error = decode_prs_document(tests::encode_test_value(&tree)).unwrap_err();
    assert_eq!(error.to_string(), "invalid PRS data: dynamic_settings.extension.global.\"damaged\": expected a MessagePack scalar");
    let global = named_entries_at(
        &mut tree,
        &["session", "dynamic_settings", "extension", "global"],
    );
    global.last_mut().unwrap().1 = Value::Map(vec![(
        "Float3".into(),
        Value::Array(vec![1.into(), "wrong".into(), 3.into()]),
    )]);
    let error = decode_prs_document(tests::encode_test_value(&tree)).unwrap_err();
    assert_eq!(error.to_string(), "invalid PRS data: dynamic_settings.extension.global.\"damaged\": [1]: expected a MessagePack scalar");
}

#[test]
fn dynamic_maps_replace_duplicate_keys_but_records_reject_duplicate_fields() {
    let mut scene = Session::new();
    scene.registry.dynamic_settings.assign(
        "extension",
        "count",
        Some("object"),
        Some(patinae_settings::SettingValue::Int(7)),
    );
    let initial = saved_tree(&scene);
    for (path, key) in [
        (&["session", "dynamic_settings"][..], "extension"),
        (
            &["session", "dynamic_settings", "extension", "per_object"][..],
            "object",
        ),
    ] {
        let mut tree = initial.clone();
        named_entries_at(&mut tree, path).push((key.into(), Value::Map(Vec::new())));
        let doc = decode_prs_document(tests::encode_test_value(&tree)).unwrap();
        assert!(doc.session.registry.dynamic_settings.is_empty());
        assert!(!doc.skipped_fields);
    }

    let mut tree = initial;
    named_entries_at(&mut tree, &["session", "dynamic_settings", "extension"])
        .push(("global".into(), Value::Map(Vec::new())));
    assert_eq!(
        decode_prs_document(tests::encode_test_value(&tree))
            .unwrap_err()
            .to_string(),
        "deserialization error: session: dynamic_settings: DynamicSettingStore: duplicate field global"
    );
}

#[test]
fn unknown_dynamic_variants_do_not_consume_the_nesting_budget() {
    let mut scene = Session::new();
    scene.registry.dynamic_settings.assign(
        "extension",
        "count",
        None,
        Some(patinae_settings::SettingValue::Int(7)),
    );
    let mut tree = saved_tree(&scene);
    let global = named_entries_at(
        &mut tree,
        &["session", "dynamic_settings", "extension", "global"],
    );
    // More siblings than the MessagePack decoder's maximum recursion depth.
    let count = global.pop().unwrap();
    global.extend((0..1100).map(|i| {
        (
            format!("future{i}").into(),
            Value::Map(vec![("Future".into(), Value::Array(vec![Value::Nil]))]),
        )
    }));
    global.push(count);
    global.push((
        "count".into(),
        Value::Map(vec![("Future".into(), Value::Nil)]),
    ));
    let document = decode_prs_document(tests::encode_test_value(&tree)).unwrap();
    assert!(document.skipped_fields);
    assert_eq!(
        document.session.registry.dynamic_settings,
        scene.registry.dynamic_settings
    );
}

#[test]
fn v9_reordered_fields_defaults_unknown_overrides_and_resave() {
    use patinae_scene::Object;
    fn reverse_keys(value: &mut Value) {
        match value {
            Value::Array(values) => values.iter_mut().for_each(reverse_keys),
            Value::Map(entries) => {
                entries.reverse();
                entries
                    .iter_mut()
                    .for_each(|(_, value)| reverse_keys(value));
            }
            _ => {}
        }
    }

    let mut session = tests::cartoon_session_with_restore();
    session.settings.ui.transparent_panels = true;
    session.settings.ui.orthoscopic = false;
    session
        .registry
        .get_molecule_mut("mol")
        .unwrap()
        .get_or_create_overrides()
        .cartoon
        .power = Some(2.75);
    let mut tree = saved_tree(&session);
    reverse_keys(&mut tree);
    let decode = |tree: &Value| decode_prs_document(tests::encode_test_value(tree)).unwrap();
    assert!(decode(&tree).warning_messages().is_empty());
    let ui = named_entries_at(&mut tree, &["session", "settings", "ui"]);
    assert!(!ui.iter().any(|(key, _)| key.as_str() == Some("antialias")));
    ui.retain(|(key, _)| key.as_str() != Some("selection_width"));
    ui.push(("antialias".into(), 4.into()));
    named_entries_at(&mut tree, &["session", "registry"]).push(("future".into(), Value::Nil));
    let registry = tests::test_map_field_mut(session_value_mut(&mut tree).unwrap(), "registry");
    let Value::Array(owners) = tests::test_map_field_mut(registry, "molecules") else {
        unreachable!()
    };
    let Value::Array(first) = &mut owners[0] else {
        unreachable!()
    };
    named_entries_at(&mut first[1], &[]).push(("future_snapshot".into(), Value::Nil));
    named_entries_at(&mut first[1], &["molecule"])
        .push(("future_molecular_data".into(), Value::Nil));
    let cartoon = named_entries_at(&mut first[1], &["overrides", "cartoon"]);
    cartoon.retain(|(key, _)| key.as_str() != Some("sampling"));
    cartoon.push(("retired_option".into(), 2.into()));

    let document = decode(&tree);
    let ui = &document.session.settings.ui;
    assert!(ui.transparent_panels);
    assert!(!ui.orthoscopic);
    assert_eq!(
        ui.selection_width,
        Session::new().settings.ui.selection_width
    );
    let overrides = document
        .session
        .registry
        .get_molecule("mol")
        .unwrap()
        .overrides()
        .unwrap();
    assert_eq!(overrides.cartoon.power, Some(2.75));
    assert_eq!(overrides.cartoon.sampling, None);
    assert_eq!(document.warning_messages().len(), 1);
    assert!(document.warning_messages()[0].contains("omit"));
    let clean = saved_tree(&document.session);
    assert!(decode(&clean).warning_messages().is_empty());
}

#[test]
fn v9_reports_malformed_known_records_and_rejects_positional_ui() {
    let base = saved_tree(&tests::cartoon_session_with_restore());
    for (field, bad) in [
        ("selection_width", Value::from("bad")),
        ("transparent_panels", Value::from(1)),
    ] {
        let mut tree = base.clone();
        let fields = named_entries_at(&mut tree, &["session", "settings", "ui"]);
        fields
            .iter_mut()
            .find(|(k, _)| k.as_str() == Some(field))
            .unwrap()
            .1 = bad;
        let err = decode_prs_document(tests::encode_test_value(&tree))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("settings") && err.contains("ui") && err.contains(field),
            "{err}"
        );
    }
    for key in ["selection_width", "future_field"] {
        let mut tree = base.clone();
        let fields = named_entries_at(&mut tree, &["session", "settings", "ui"]);
        fields.extend([(key.into(), 7.into()), (key.into(), 8.into())]);
        let err = decode_prs_document(tests::encode_test_value(&tree))
            .unwrap_err()
            .to_string();
        assert!(err.contains("duplicate") && err.contains(key), "{err}");
    }
    let mut tree = base.clone();
    named_entries_at(&mut tree, &["session", "registry"])
        .retain(|(key, _)| key.as_str() != Some("render_order"));
    assert!(decode_prs_document(tests::encode_test_value(&tree))
        .unwrap_err()
        .to_string()
        .contains("render_order"));

    let mut tree = base;
    let settings = tests::test_map_field_mut(session_value_mut(&mut tree).unwrap(), "settings");
    let ui = tests::test_map_field_mut(settings, "ui");
    // All three trailing values are booleans. A positional reader can silently
    // assign them to the wrong options after the declaration order changes.
    *ui = Value::Array(vec![
        "Dark".into(),
        "Residues".into(),
        0.5.into(),
        4.into(),
        3.5.into(),
        true.into(),
        false.into(),
        false.into(),
    ]);
    let err = decode_prs_document(tests::encode_test_value(&tree))
        .unwrap_err()
        .to_string();
    assert!(err.contains("ui") && err.contains("named record"), "{err}");
    *tests::test_map_field_mut(&mut tree, "prs_format_version") = 8.into();
    let legacy = decode_prs_document(tests::encode_test_value(&tree)).unwrap();
    assert_eq!(
        legacy.session.settings.ui.theme,
        patinae_settings::ThemeMode::System
    );
    assert!(legacy.session.settings.ui.transparent_panels);
    assert!(!legacy.session.settings.ui.opaque_background);
    assert!(!legacy.session.settings.ui.orthoscopic);
    assert_eq!(legacy.session.settings.ui.selection_width, 3.5);
}

#[test]
fn raw_named_snapshot_and_legacy_document_share_field_compatibility() {
    let mut tree = saved_tree(&Session::new());
    *tests::test_map_field_mut(&mut tree, "prs_format_version") = 8.into();
    named_entries_at(&mut tree, &["session", "settings", "ui"])
        .push(("antialias".into(), 4.into()));
    let legacy = decode_prs_document(tests::encode_test_value(&tree)).unwrap();
    assert!(legacy.warning_messages().is_empty());
    let raw = session_value_mut(&mut tree).unwrap();
    named_entries_at(raw, &["registry"]).push(("future".into(), Value::Nil));
    let bytes = tests::encode_test_value(raw);
    assert!(decode_session_snapshot(&bytes).is_ok());
    assert!(decode_prs_document(&bytes)
        .unwrap()
        .warning_messages()
        .iter()
        .any(|w| w.contains("omit")));
}

#[test]
fn raw_snapshot_rejects_envelopes_including_v1_without_producer() {
    let current = saved_tree(&Session::new());
    let (_, session) = session_value(&current).unwrap();
    let legacy = Value::Map(vec![
        ("prs_format_version".into(), 1.into()),
        ("session".into(), session.clone()),
    ]);
    for tree in [legacy, current] {
        assert!(decode_session_snapshot(&tests::encode_test_value(&tree)).is_err());
    }
}

#[cfg(test)]
fn selection_session() -> Session {
    use patinae_mol::{
        Atom, CoordSet, Element, InstanceGroup, InstanceTable, ObjectInstance, ObjectMolecule,
        IDENTITY_INSTANCE,
    };
    use patinae_scene::{MoleculeObject, Object};

    let mut molecule = ObjectMolecule::new("obj");
    for name in ["CA", "CB", "CG"] {
        molecule.add_atom(Atom::new(name, Element::Carbon));
    }
    molecule.add_coord_set(CoordSet::from_vec3(
        &[lin_alg::f32::Vec3::new(0.0, 0.0, 0.0); 3],
    ));
    let mut object = MoleculeObject::with_name(molecule, "obj");
    object.state_mut().instances = Some(InstanceTable {
        groups: vec![InstanceGroup::default()],
        copies: vec![
            ObjectInstance {
                group: 0,
                transform: IDENTITY_INSTANCE,
            };
            2
        ],
    });
    let mut session = Session::new();
    session.insert_object(Box::new(object));
    session
}

/// Non-empty copy rows selected by a named selection, through the scene query.
#[cfg(test)]
fn selected_copies(session: &Session, expression: &str) -> Vec<(Option<u32>, Vec<usize>)> {
    session
        .selection_query()
        .evaluate(expression, None)
        .unwrap()
        .into_rows()
        .filter(|(_, _, atoms)| atoms.any())
        .map(|(_, copy, atoms)| (copy, atoms.raw_indices().collect()))
        .collect()
}

#[test]
fn v9_selection_membership_keeps_copies_without_reevaluation() {
    let mut session = selection_session();
    session.import_selections([
        ("copy".into(), "name CB and instance 2".into(), true),
        ("empty".into(), "name XX".into(), true),
    ]);
    // A reevaluated expression would now select nothing.
    session
        .registry
        .get_molecule_mut("obj")
        .unwrap()
        .molecule_mut()
        .get_atom_mut(patinae_mol::AtomIndex(1))
        .unwrap()
        .name = "CX".into();

    let tree = saved_tree(&session);
    let restored = decode_prs_document(tests::encode_test_value(&tree))
        .unwrap()
        .session;
    let entry = restored.selections.get("copy").unwrap();

    assert_eq!(entry.expression, "name CB and instance 2");
    assert_eq!(selected_copies(&restored, "copy"), [(Some(1), vec![1])]);
    // An empty definition stays fixed rather than selecting the renamed atom.
    assert!(restored.selections.contains("empty"));
    assert_eq!(selected_copies(&restored, "empty"), []);
}

#[test]
fn saved_selection_masks_must_match_the_scene_in_documents_and_raw_sessions() {
    let mut session = selection_session();
    session.import_selections([("copy".into(), "name CB and instance 2".into(), true)]);
    let tree = saved_tree(&session);
    fn object(tree: &mut Value) -> &mut Value {
        let session = tests::test_map_field_mut(tree, "session");
        let selections = tests::test_map_field_mut(session, "selections");
        let selections = tests::test_map_field_mut(selections, "selections");
        let entry = tests::test_map_field_mut(selections, "copy");
        let Value::Array(objects) = tests::test_map_field_mut(entry, "members") else {
            panic!("membership must be a list");
        };
        &mut objects[0]
    }
    let raw = |tree: &Value| match tree {
        Value::Map(fields) => fields
            .iter()
            .find(|(key, _)| key.as_str() == Some("session"))
            .map(|(_, session)| session.clone())
            .unwrap(),
        _ => panic!("document must be a map"),
    };

    let mut stale_count = tree.clone();
    let Value::Array(masks) = tests::test_map_field_mut(object(&mut stale_count), "masks") else {
        panic!("masks must be a list");
    };
    *tests::test_map_field_mut(&mut masks[0], "len") = 4.into();
    let mut missing_copy = tree.clone();
    let Value::Array(copies) = tests::test_map_field_mut(object(&mut missing_copy), "copies")
    else {
        panic!("copy rows must be a list");
    };
    copies[0] = Value::Array(vec![5.into(), 0.into()]);

    assert_eq!(
        decode_prs_document(tests::encode_test_value(&missing_copy))
            .unwrap_err()
            .to_string(),
        "deserialization error: session: selection 'copy': 'obj' has no copy 6"
    );
    for broken in [stale_count, missing_copy] {
        assert!(decode_prs_document(tests::encode_test_value(&broken)).is_err());
        assert!(decode_prs_document(tests::encode_test_value(&raw(&broken))).is_err());
    }
    let restored = decode_prs_document(tests::encode_test_value(&raw(&tree)))
        .unwrap()
        .session;
    assert_eq!(selected_copies(&restored, "copy"), [(Some(1), vec![1])]);
}

#[test]
fn expression_only_selection_from_older_prs_is_resolved_once() {
    let mut tree = saved_tree(&selection_session());
    *tests::test_map_field_mut(&mut tree, "prs_format_version") = 8.into();
    // Version 8 stored only the expression and visibility of a selection.
    let session = tests::test_map_field_mut(&mut tree, "session");
    let selections = tests::test_map_field_mut(session, "selections");
    *tests::test_map_field_mut(selections, "selections") = Value::Map(vec![(
        "legacy".into(),
        Value::Map(vec![
            ("expression".into(), "name CB".into()),
            ("visible".into(), false.into()),
        ]),
    )]);

    let restored = decode_prs_document(tests::encode_test_value(&tree))
        .unwrap()
        .session;
    let entry = restored.selections.get("legacy").unwrap();

    assert!(!entry.visible);
    assert_eq!(
        selected_copies(&restored, "legacy"),
        [(Some(0), vec![1]), (Some(1), vec![1])]
    );
}

#[test]
fn movie_scene_keys_keep_independent_views_in_positional_and_current_prs() {
    use patinae_scene::{GroupObject, SceneStoreMask};

    let mut session = Session::new();
    session.registry.add(GroupObject::new("group"));
    session.scenes.store(
        "show",
        SceneStoreMask::ACTIVE,
        &session.camera,
        &session.registry,
    );
    session.registry.enable("group", false).unwrap();
    session.movie.set_frame_count(3);
    session
        .movie
        .store_camera_keyframe(0, session.camera.current_view());
    session.camera.view_mut().origin.x = 8.;
    // Older writers included a camera even for scenes without VIEW.
    session
        .movie
        .store_scene_keyframe(2, "show", Some(session.camera.current_view()));
    let old = tests::positional_test_document(&session);
    let mut loaded = decode_prs_document(tests::encode_test_value(&old))
        .unwrap()
        .session;
    let last = loaded.movie.frame_at(2).unwrap();
    assert!(last.is_camera_keyframe);
    assert_eq!(last.view.as_ref().unwrap().origin.x, 8.);
    assert_eq!(last.scene_name.as_deref(), Some("show"));

    loaded.movie.store_scene_keyframe(1, "show", None);
    loaded.movie.interpolate_keyframes(false);
    loaded.movie.goto_frame(1);
    let expected = loaded.movie.interpolated_view().unwrap().to_pymol_array();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("movie.prs");
    save_prs(&loaded, &path).unwrap();
    let mut restored = load_prs(&path).unwrap();
    assert_eq!(
        restored.scenes.get("show").unwrap().storemask,
        SceneStoreMask::ACTIVE
    );
    let middle = restored.movie.frame().unwrap();
    assert_eq!(middle.scene_name.as_deref(), Some("show"));
    assert!(middle.view.is_none() && !middle.is_camera_keyframe);
    assert!(restored.movie.frame_at(2).unwrap().is_camera_keyframe);
    restored.movie.interpolate_keyframes(false);
    assert!(!restored.registry.get("group").unwrap().is_enabled());
    assert!(restored.sync_movie_frame());
    assert!(restored.registry.get("group").unwrap().is_enabled());
    assert_eq!(restored.camera.current_view().to_pymol_array(), expected);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lin_alg::f32::{Mat4, Vec3};
    use patinae_color::ColorValue;
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule, RepMask};
    use patinae_scene::{
        AtomAnchor, Camera, GroupObject, LabelEntity, LabelObject, MeasurementAnchor,
        MeasurementEntry, MeasurementKind, MeasurementObject, MoleculeObject, Object, SceneManager,
        ViewManager,
    };
    use patinae_settings::groups::{RecentPickLimit, UiSettings};
    use patinae_settings::{ObjectOverrides, Settings};
    use serde::Serialize;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    #[ignore = "requires the local user session in _tests"]
    fn local_1bna_v3_loads_and_resaves() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../_tests/1bna_new_v3.prs");
        let original = fs::read(&path).unwrap();
        let document = load_prs_document(&path).expect("legacy 1bna session must load");
        assert_eq!(document.session.registry.names().count(), 2);
        let (dir, upgraded_path) = temp_prs_path("1bna-v3-upgraded");
        save_prs(&document.session, &upgraded_path).unwrap();
        let upgraded = load_prs_document(&upgraded_path).unwrap();
        assert_eq!(upgraded.prs_format_version, PRS_FORMAT_VERSION);
        assert_eq!(upgraded.session.registry.names().count(), 2);
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    #[ignore = "requires the local PRS corpus in _tests"]
    fn local_prs_corpus_matches_binary_decoder() {
        fn binary_decode(bytes: &[u8]) -> Result<PrsDocument, PrsError> {
            let staged = stage_prs_payload(bytes)?;
            let mut encoded = Vec::new();
            rmpv::encode::write_value(&mut encoded, &staged.root).unwrap();
            match rmp_serde::from_slice::<PrsDocument>(&encoded) {
                Ok(document) => Ok(document),
                Err(error) => rmp_serde::from_slice::<Session>(&encoded)
                    .map(PrsDocument::legacy)
                    .map_err(|_| PrsError::Deserialize(error)),
            }
        }

        fn canonical(value: &mut Value) {
            match value {
                Value::Array(values) => values.iter_mut().for_each(canonical),
                Value::Map(values) => {
                    for (key, value) in values.iter_mut() {
                        canonical(key);
                        canonical(value);
                    }
                    values.sort_by_cached_key(|(key, _)| {
                        let mut bytes = Vec::new();
                        rmpv::encode::write_value(&mut bytes, key).unwrap();
                        bytes
                    });
                }
                _ => {}
            }
        }

        fn snapshot(document: &PrsDocument) -> Value {
            let bytes = rmp_serde::to_vec_named(document).unwrap();
            let mut value = rmpv::decode::read_value(&mut bytes.as_slice()).unwrap();
            canonical(&mut value);
            value
        }

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../_tests");
        let mut accepted = 0;
        for name in [
            "1BNA.prs",
            "1a6u.prs",
            "1bna_new.prs",
            "1bna_new_v3.prs",
            "1fsd.prs",
            "my_session.prs",
        ] {
            let path = root.join(name);
            let original = fs::read(&path).unwrap();
            let bytes = read_prs_bytes(&path).unwrap();
            match (binary_decode(&bytes), decode_prs_document(&bytes)) {
                (Err(_), Ok(actual)) if name == "1bna_new.prs" => {
                    let mol = actual
                        .session
                        .registry
                        .get_molecule("1BNA")
                        .unwrap()
                        .molecule();
                    assert_eq!((mol.atom_count(), mol.bond_count()), (566, 544));
                    let current = saved_tree(&actual.session);
                    let bytes = encode_test_value(&current);
                    assert_eq!(
                        snapshot(&decode_prs_document(&bytes).unwrap()),
                        snapshot(&binary_decode(&bytes).unwrap())
                    );
                    accepted += 1;
                }
                (Ok(expected), Ok(actual)) => {
                    assert_eq!(snapshot(&actual), snapshot(&expected), "{name}");
                    assert_eq!(
                        actual.warning_messages(),
                        expected.warning_messages(),
                        "{name}"
                    );
                    let (dir, saved) = temp_prs_path(&format!("corpus-{name}"));
                    save_prs(&actual.session, &saved).unwrap();
                    let saved_bytes = read_prs_bytes(&saved).unwrap();
                    assert_eq!(
                        snapshot(&decode_prs_document(&saved_bytes).unwrap()),
                        snapshot(&binary_decode(&saved_bytes).unwrap()),
                        "re-saved {name}"
                    );
                    fs::remove_dir_all(dir).unwrap();
                    accepted += 1;
                    // Informational only: no timing assertions in compatibility tests.
                    let start = std::time::Instant::now();
                    for _ in 0..5 {
                        std::hint::black_box(binary_decode(&bytes).unwrap());
                    }
                    let old = start.elapsed();
                    let start = std::time::Instant::now();
                    for _ in 0..5 {
                        std::hint::black_box(decode_prs_document(&bytes).unwrap());
                    }
                    eprintln!(
                        "{name}: 5 loads, binary={old:?}, tree={:?}",
                        start.elapsed()
                    );
                }
                (Err(expected), Err(actual)) => {
                    eprintln!("{name}: rejected by both: {expected}; {actual}")
                }
                (expected, actual) => panic!("{name}: binary={expected:?}; tree={actual:?}"),
            }
            assert_eq!(fs::read(path).unwrap(), original);
        }
        // The raw v0.3.3 and versioned v3 samples are both supported.
        assert_eq!(
            accepted, 2,
            "the supported legacy fixtures must remain readable"
        );
    }

    fn temp_prs_path(name: &str) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("patinae_prs_test_{}_{}", name, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.prs");
        (dir, path)
    }

    pub(super) fn cartoon_session_with_restore() -> Session {
        let mut session = Session::new();
        let mut mol = ObjectMolecule::new("mol");
        mol.add_atom(Atom::new("CA", Element::Carbon));
        mol.add_coord_set(CoordSet::from_vec3(&[Vec3::new(0.0, 0.0, 0.0)]));
        let mut obj = MoleculeObject::with_name(mol, "mol");
        obj.state_mut().hide_draw_rep(RepMask::CARTOON);
        session.registry.add(obj);
        session
    }

    #[test]
    fn tagged_colors_survive_prs_and_only_legacy_documents_accept_untagged_colors() {
        let mut session = cartoon_session_with_restore();
        session.settings.stick.color = ColorValue::rgb(0, 0, 2);
        session.settings.sphere.color = ColorValue::palette(0xabcdef);
        session.settings.cartoon.color = ColorValue::scheme(0xffffff);
        let document = PrsDocumentRef {
            prs_format_version: PRS_FORMAT_VERSION,
            producer: PRS_PRODUCER,
            producer_version: PRS_PRODUCER_VERSION,
            session: &session,
        };
        let mut value = rmpv::decode::read_value(&mut Cursor::new(
            rmp_serde::to_vec_named(&document).unwrap(),
        ))
        .unwrap();
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, &value).unwrap();
        let restored = decode_prs_document(&bytes).unwrap();
        assert_eq!(
            restored.session.settings.stick.color,
            ColorValue::rgb(0, 0, 2)
        );
        assert_eq!(
            restored.session.settings.sphere.color,
            ColorValue::palette(0xabcdef)
        );
        assert_eq!(
            restored.session.settings.cartoon.color,
            ColorValue::scheme(0xffffff)
        );

        let settings = test_map_field_mut(test_map_field_mut(&mut value, "session"), "settings");
        *test_map_field_mut(test_map_field_mut(settings, "sphere"), "color") =
            Value::from(0xabcdef);
        *test_map_field_mut(test_map_field_mut(settings, "stick"), "color") = Value::from(2);
        bytes.clear();
        rmpv::encode::write_value(&mut bytes, &value).unwrap();
        assert!(decode_prs_document(&bytes).is_err());

        *test_map_field_mut(&mut value, "prs_format_version") = Value::from(6);
        bytes.clear();
        rmpv::encode::write_value(&mut bytes, &value).unwrap();
        let restored = decode_prs_document(&bytes).unwrap();
        assert_eq!(
            restored.session.settings.stick.color,
            ColorValue::palette(2)
        );
        assert_eq!(
            restored.session.settings.sphere.color,
            ColorValue::rgb(0xab, 0xcd, 0xef)
        );
    }

    pub(super) fn instanced_session() -> Session {
        use patinae_mol::{InstanceGroup, InstanceTable, ObjectInstance, IDENTITY_INSTANCE};
        let mut session = cartoon_session_with_restore();
        let mut moved = IDENTITY_INSTANCE;
        moved[3][0] = 10.;
        session
            .registry
            .get_molecule_mut("mol")
            .unwrap()
            .state_mut()
            .instances = Some(InstanceTable {
            groups: vec![InstanceGroup::default()],
            copies: vec![
                ObjectInstance {
                    group: 0,
                    transform: IDENTITY_INSTANCE,
                },
                ObjectInstance {
                    group: 0,
                    transform: moved,
                },
            ],
        });
        let a = AtomAnchor::with_instance("mol", patinae_mol::AtomIndex(0), Some(0));
        let b = AtomAnchor::with_instance("mol", patinae_mol::AtomIndex(0), Some(1));
        session.registry.add(
            MeasurementObject::with_entities(
                "between",
                MeasurementKind::Distance,
                vec![MeasurementEntry::new(vec![a, b])],
            )
            .unwrap(),
        );
        session
    }

    #[test]
    fn label_offsets_round_trip_and_old_named_and_positional_sessions_default_to_zero() {
        let mut session = cartoon_session_with_restore();
        let anchor = AtomAnchor::new("mol", patinae_mol::AtomIndex(0));
        let mut labels = LabelObject::with_entities(
            "labels",
            vec![
                LabelEntity::new(anchor.clone(), "first"),
                LabelEntity::new(anchor.clone(), "second"),
            ],
        );
        labels.set_label_offset(1, [25.0, -12.5]);
        session.registry.add(labels);
        for (name, kind) in [
            ("distance", MeasurementKind::Distance),
            ("angle", MeasurementKind::Angle),
            ("dihedral", MeasurementKind::Dihedral),
        ] {
            let mut object = MeasurementObject::new(name, kind);
            object
                .add_entries(vec![
                    MeasurementEntry::new(vec![anchor.clone(); kind.anchor_count()]),
                    MeasurementEntry::new(vec![anchor.clone(); kind.anchor_count()]),
                ])
                .unwrap();
            object.set_label_offset(1, [-30.0, 18.0]);
            session.registry.add(object);
        }
        fn strip_offsets(value: &mut Value) {
            match value {
                Value::Map(fields) => {
                    fields.retain(|(name, _)| name.as_str() != Some("label_offset"));
                    for (_, child) in fields {
                        strip_offsets(child);
                    }
                }
                Value::Array(values) => {
                    for child in values {
                        strip_offsets(child);
                    }
                }
                _ => {}
            }
        }
        for named in [false, true] {
            for legacy in [false, true] {
                let mut document = if named {
                    named_test_document(&session)
                } else {
                    positional_test_document(&session)
                };
                if legacy {
                    if named {
                        *test_map_field_mut(&mut document, "prs_format_version") = Value::from(5);
                        strip_offsets(&mut document);
                    } else {
                        document.as_array_mut_for_test()[0] = Value::from(5);
                        let registry = document.as_array_mut_for_test()[3].as_array_mut_for_test()
                            [0]
                        .as_array_mut_for_test();
                        for (collection, entities_index) in
                            [(REGISTRY_LABELS_INDEX, 1), (REGISTRY_MEASUREMENTS_INDEX, 1)]
                        {
                            for owner in registry[collection].as_array_mut_for_test() {
                                for entity in owner.as_array_mut_for_test()[1]
                                    .as_array_mut_for_test()[entities_index]
                                    .as_array_mut_for_test()
                                {
                                    entity.as_array_mut_for_test().pop();
                                }
                            }
                        }
                    }
                }
                let restored = decode_prs_document(encode_test_value(&document))
                    .unwrap()
                    .session;
                let labels = restored.registry.get_label("labels").unwrap();
                assert_eq!(labels.entities()[0].label_offset(), [0.0; 2]);
                assert_eq!(
                    labels.entities()[1].label_offset(),
                    if legacy { [0.0; 2] } else { [25.0, -12.5] }
                );
                for name in ["distance", "angle", "dihedral"] {
                    let entries = restored.registry.get_measurement(name).unwrap().entries();
                    assert_eq!(entries[0].label_offset(), [0.0; 2]);
                    assert_eq!(
                        entries[1].label_offset(),
                        if legacy { [0.0; 2] } else { [-30.0, 18.0] }
                    );
                }
            }
        }
    }

    #[test]
    fn instanced_document_roundtrip_keeps_source_and_copy_measurements() {
        for named in [true, false] {
            let session = instanced_session();
            let value = if named {
                named_test_document(&session)
            } else {
                positional_test_document(&session)
            };
            let restored = decode_prs_document(encode_test_value(&value))
                .unwrap()
                .session;
            let object = restored.registry.get_molecule("mol").unwrap();
            assert_eq!(object.molecule().atom_count(), 1);
            assert_eq!(object.displayed_atom_count(), 2);
            assert_eq!(object.storage_mode(), patinae_mol::StorageMode::Instanced);
            let measurement = restored.registry.get_measurement("between").unwrap();
            let anchors = &measurement.entries()[0].anchors;
            assert_eq!(anchors[0].instance, Some(0));
            assert_eq!(anchors[1].instance, Some(1));
            let first = object
                .instance_world_coord(anchors[0].atom_index, anchors[0].instance)
                .unwrap();
            let second = object
                .instance_world_coord(anchors[1].atom_index, anchors[1].instance)
                .unwrap();
            assert_eq!(second.x - first.x, 10.);
        }
    }

    #[test]
    fn invalid_instance_matrix_is_rejected_before_reconstruction() {
        let mut session = instanced_session();
        session
            .registry
            .get_molecule_mut("mol")
            .unwrap()
            .state_mut()
            .instances
            .as_mut()
            .unwrap()
            .copies[0]
            .transform[0][0] = 3.;
        let error =
            decode_prs_document(encode_test_value(&named_test_document(&session))).unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid PRS data: invalid instance table: Parse error: instance matrix must be rigid"
        );
    }

    #[test]
    fn version_three_missing_instance_fields_defaults_to_explicit() {
        fn strip(value: &mut Value) {
            match value {
                Value::Map(fields) => {
                    fields.retain(|(k, _)| !matches!(k.as_str(), Some("instances" | "assembly")));
                    for (_, child) in fields {
                        strip(child);
                    }
                }
                Value::Array(values) => {
                    for child in values {
                        strip(child);
                    }
                }
                _ => {}
            }
        }
        let session = cartoon_session_with_restore();
        let mut document = named_test_document(&session);
        *test_map_field_mut(&mut document, "prs_format_version") = Value::from(3);
        strip(&mut document);
        let restored = decode_prs_document(encode_test_value(&document)).unwrap();
        assert_eq!(restored.prs_format_version, 3);
        assert_eq!(
            restored
                .session
                .registry
                .get_molecule("mol")
                .unwrap()
                .storage_mode(),
            patinae_mol::StorageMode::Explicit
        );
    }

    #[test]
    fn version_four_without_entities_loads_and_entities_round_trip() {
        let mut session = cartoon_session_with_restore();
        let molecule = session
            .registry
            .get_molecule_mut("mol")
            .unwrap()
            .molecule_mut();
        let residue = std::sync::Arc::make_mut(
            &mut molecule
                .get_atom_mut(patinae_mol::AtomIndex(0))
                .unwrap()
                .residue,
        );
        residue.set_labels(Some(patinae_mol::ResidueLabels::new(
            std::sync::Arc::new(patinae_mol::ResidueLabelChain::new(
                Some(std::sync::Arc::from("L-01")),
                Some(std::sync::Arc::from("001x")),
            )),
            Some(9),
        )));
        let entity = patinae_mol::Entity {
            id: "1".to_owned(),
            kind: Some(patinae_mol::EntityKind::Polymer),
            polymer: Some(patinae_mol::EntityPolymer {
                kind: Some(patinae_mol::PolymerKind::PeptideL),
                sequence: vec!["MET".to_owned(), "GLY".to_owned()],
                alternatives: [(2, vec!["ALA".to_owned()])].into(),
            }),
        };
        session
            .registry
            .get_molecule_mut("mol")
            .unwrap()
            .molecule_mut()
            .entities = vec![entity.clone()];

        let document = named_test_document(&session);
        let restored = decode_prs_document(encode_test_value(&document)).unwrap();
        let molecule = restored.session.registry.get_molecule("mol").unwrap();
        assert_eq!(molecule.molecule().entities, [entity]);
        assert_eq!(
            molecule.molecule().atoms_slice()[0].residue.label_asym_id(),
            Some("L-01")
        );
        assert_eq!(
            molecule.molecule().atoms_slice()[0]
                .residue
                .label_entity_id(),
            Some("001x")
        );
        assert_eq!(
            molecule.molecule().atoms_slice()[0].residue.label_seq_id(),
            Some(9)
        );

        fn strip(value: &mut Value) {
            match value {
                Value::Map(fields) => {
                    fields.retain(|(k, _)| {
                        !matches!(
                            k.as_str(),
                            Some("entities" | "label_asym_id" | "label_entity_id" | "label_seq_id")
                        )
                    });
                    for (_, child) in fields {
                        strip(child);
                    }
                }
                Value::Array(values) => {
                    for child in values {
                        strip(child);
                    }
                }
                _ => {}
            }
        }
        let mut document = named_test_document(&session);
        *test_map_field_mut(&mut document, "prs_format_version") = Value::from(4);
        strip(&mut document);
        let restored = decode_prs_document(encode_test_value(&document)).unwrap();
        assert_eq!(restored.prs_format_version, 4);
        let molecule = restored.session.registry.get_molecule("mol").unwrap();
        assert!(molecule.molecule().entities.is_empty());
        assert_eq!(
            molecule.molecule().atoms_slice()[0].residue.label_seq_id(),
            None
        );
    }

    #[test]
    fn positional_version_three_without_appended_fields_loads_as_explicit() {
        let mut session = cartoon_session_with_restore();
        session.registry.add(LabelObject::with_entities(
            "labels",
            vec![LabelEntity::new(
                AtomAnchor::new("mol", patinae_mol::AtomIndex(0)),
                "CA",
            )],
        ));
        let mut value = positional_test_document(&session);
        first_test_label_anchor_mut(&mut value).pop();
        let document = value.as_array_mut_for_test();
        document[0] = Value::from(3);
        let registry = document[3].as_array_mut_for_test()[0].as_array_mut_for_test();
        let owner =
            registry[REGISTRY_MOLECULES_INDEX].as_array_mut_for_test()[0].as_array_mut_for_test();
        let snapshot = owner[1].as_array_mut_for_test();
        // Version 3 predates both trailing ObjectMolecule fields: assembly and entities.
        assert_eq!(snapshot[0].as_array_mut_for_test().len(), 12);
        snapshot[0].as_array_mut_for_test().pop();
        snapshot[0].as_array_mut_for_test().pop();
        snapshot[1].as_array_mut_for_test().pop();
        for owner in registry[4].as_array_mut_for_test() {
            owner.as_array_mut_for_test()[1]
                .as_array_mut_for_test()
                .pop();
        }
        let decoded = decode_prs_document(encode_test_value(&value)).unwrap();
        assert_eq!(
            decoded
                .session
                .registry
                .get_molecule("mol")
                .unwrap()
                .storage_mode(),
            patinae_mol::StorageMode::Explicit
        );
        assert_eq!(
            decoded
                .session
                .registry
                .get_label("labels")
                .unwrap()
                .entities()[0]
                .anchor()
                .instance,
            None
        );
    }

    #[test]
    fn borrowed_registry_preserves_named_and_positional_messagepack_bytes() {
        let mut session = cartoon_session_with_restore();
        session.registry.add(LabelObject::with_entities(
            "labels",
            vec![LabelEntity::new(
                AtomAnchor::new("mol", patinae_mol::AtomIndex(0)),
                "CA label",
            )],
        ));
        session.registry.add(GroupObject::new("group"));
        session.registry.add_to_group("group", "mol");
        let snapshot = session.registry.to_snapshot();
        assert_eq!(
            rmp_serde::to_vec(&session.registry).unwrap(),
            rmp_serde::to_vec(&snapshot).unwrap()
        );
        assert_eq!(
            rmp_serde::to_vec_named(&session.registry).unwrap(),
            rmp_serde::to_vec_named(&snapshot).unwrap()
        );
    }

    #[test]
    fn streaming_save_preserves_uncompressed_prs_bytes() {
        let session = cartoon_session_with_restore();
        let expected = rmp_serde::to_vec_named(&PrsDocumentRef {
            prs_format_version: PRS_FORMAT_VERSION,
            producer: PRS_PRODUCER,
            producer_version: PRS_PRODUCER_VERSION,
            session: &session,
        })
        .unwrap();
        let (dir, path) = temp_prs_path("streaming_bytes");
        save_prs(&session, &path).unwrap();
        assert_eq!(read_prs_bytes(&path).unwrap(), expected);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn session_serialization_does_not_clone_molecule_atoms() {
        use std::sync::Arc;
        struct CloneGuard {
            name: Arc<str>,
            expected_owners: usize,
            bytes: usize,
        }
        impl Write for CloneGuard {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                // A full molecular snapshot increments the atom-name Arc
                // count while being serialized. Observe it during writes,
                // rather than after the temporary copy has been dropped.
                assert_eq!(
                    Arc::strong_count(&self.name),
                    self.expected_owners,
                    "serialization cloned molecular data"
                );
                self.bytes += bytes.len();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let session = cartoon_session_with_restore();
        let name = Arc::clone(
            &session
                .registry
                .get_molecule("mol")
                .unwrap()
                .molecule()
                .atoms_slice()[0]
                .name,
        );
        let expected_owners = Arc::strong_count(&name);
        let mut sink = CloneGuard {
            name,
            expected_owners,
            bytes: 0,
        };
        session
            .serialize(&mut rmp_serde::Serializer::new(&mut sink).with_struct_map())
            .unwrap();
        assert!(sink.bytes > 0);
    }

    #[test]
    fn scene_representation_colors_survive_prs_round_trip() {
        let mut session = cartoon_session_with_restore();
        let custom = session
            .named_palette
            .set("saved_custom", patinae_color::Color::GREEN);
        let color = patinae_color::ColorValue::palette(custom);
        session
            .registry
            .get_molecule_mut("mol")
            .unwrap()
            .molecule_mut()
            .get_atom_colors_mut(patinae_mol::AtomIndex(0))
            .unwrap()
            .1
            .stick = color;
        session.scenes.store(
            "colors",
            patinae_scene::SceneStoreMask::COLOR,
            &session.camera,
            &session.registry,
        );
        session
            .registry
            .get_molecule_mut("mol")
            .unwrap()
            .molecule_mut()
            .get_atom_colors_mut(patinae_mol::AtomIndex(0))
            .unwrap()
            .1
            .stick = patinae_color::ColorValue::ELEMENT;
        let (dir, path) = temp_prs_path("scene-colors");
        save_prs(&session, &path).unwrap();
        let mut loaded = load_prs(&path).unwrap();
        loaded
            .scenes
            .recall(
                "colors",
                &mut loaded.camera,
                &mut loaded.registry,
                false,
                0.0,
            )
            .unwrap();
        let restored = loaded
            .registry
            .get_molecule("mol")
            .unwrap()
            .molecule()
            .atoms_slice()[0]
            .repr
            .colors
            .stick;
        assert_eq!(restored, color);
        assert_eq!(loaded.named_palette.format_color(restored), "saved_custom");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn test_prs_round_trip() {
        let mut session = cartoon_session_with_restore();
        let mut recent_molecule = ObjectMolecule::new("recent");
        for (name, resv) in [("CA", 1), ("CB", 2)] {
            recent_molecule.add_atom(
                patinae_mol::AtomBuilder::new()
                    .name(name)
                    .element_symbol("C")
                    .resn("GLY")
                    .resv(resv)
                    .chain("A")
                    .build(),
            );
        }
        recent_molecule.add_coord_set(CoordSet::from_vec3(&[
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
        ]));
        session
            .registry
            .add(MoleculeObject::with_name(recent_molecule, "recent"));
        session.settings.behavior.max_recent_picks = 2;
        let recent_paths = [0, 1].map(|atom_index| {
            patinae_scene::canonical_atom_path_for_hit(
                &patinae_scene::PickHit {
                    instance: None,
                    object_name: "recent".to_string(),
                    object_type: patinae_scene::ObjectType::Molecule,
                    atom_index: Some(patinae_mol::AtomIndex(atom_index)),
                    position: Default::default(),
                    distance: 0.0,
                },
                session.registry.get_molecule("recent").unwrap().molecule(),
            )
            .unwrap()
        });
        for path in &recent_paths {
            session
                .recent_atoms
                .insert(path.clone(), RecentPickLimit::Bounded(2));
        }
        let (dir, path) = temp_prs_path("roundtrip");

        save_prs(&session, &path).unwrap();
        assert!(path.exists());

        let document = load_prs_document(&path).unwrap();
        assert_eq!(document.prs_format_version, PRS_FORMAT_VERSION);
        assert_eq!(document.producer.as_deref(), Some(PRS_PRODUCER));
        assert_eq!(
            document.producer_version.as_deref(),
            Some(PRS_PRODUCER_VERSION)
        );
        assert!(document
            .session
            .registry
            .get_molecule("mol")
            .unwrap()
            .draw_mask_restorable_reps()
            .is_visible(RepMask::CARTOON));
        assert_eq!(document.session.settings.behavior.max_recent_picks, 2);
        assert_eq!(
            document.session.recent_atoms.paths().collect::<Vec<_>>(),
            recent_paths.iter().map(String::as_str).collect::<Vec<_>>()
        );

        let loaded = load_prs(&path).unwrap();
        assert_eq!(loaded.clear_color, session.clear_color);
        assert!(loaded
            .registry
            .get_molecule("mol")
            .unwrap()
            .draw_mask_restorable_reps()
            .is_visible(RepMask::CARTOON));

        // Cleanup
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn measurement_objects_round_trip_with_lifecycle_data() {
        let mut session = cartoon_session_with_restore();
        let atom_index = patinae_mol::AtomIndex(0);
        let mut measurement = MeasurementObject::new("distance", MeasurementKind::Distance);
        measurement
            .add_entry(MeasurementEntry::new(vec![
                MeasurementAnchor::new("mol", atom_index),
                MeasurementAnchor::new("mol", atom_index),
            ]))
            .unwrap();
        measurement.set_color(ColorValue::palette(6));
        session.registry.add(measurement);
        assert!(session.registry.add_to_group("measurements", "distance"));
        let render_id = session.registry.render_id("distance");
        let revisions = session
            .registry
            .get_measurement("distance")
            .unwrap()
            .revisions();
        let (dir, path) = temp_prs_path("measurement_roundtrip");

        save_prs(&session, &path).unwrap();
        let loaded = load_prs(&path).unwrap();

        let measurement = loaded.registry.get_measurement("distance").unwrap();
        assert_eq!(measurement.kind(), MeasurementKind::Distance);
        assert_eq!(measurement.len(), 1);
        assert_eq!(measurement.state().color, ColorValue::palette(6));
        assert!(measurement.has_explicit_color());
        assert_eq!(measurement.revisions(), revisions);
        assert_eq!(loaded.registry.render_id("distance"), render_id);
        assert_eq!(
            loaded.registry.parent_group("distance"),
            Some("measurements")
        );
        assert_eq!(measurement.entries()[0].anchors[0].object_name, "mol");
        assert_eq!(measurement.entries()[0].anchors[0].atom_index, atom_index);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_raw_session_loads_as_format_v1_without_producer_metadata() {
        let session = Session::new();
        let (dir, path) = temp_prs_path("legacy_empty");
        let data = rmp_serde::to_vec_named(&session).unwrap();
        write_prs_bytes(&path, &data).unwrap();

        let document = load_prs_document(&path).unwrap();

        assert_eq!(document.prs_format_version, PRS_LEGACY_FORMAT_VERSION);
        assert_eq!(document.producer, None);
        assert_eq!(document.producer_version, None);
        assert_eq!(document.session.clear_color, session.clear_color);
        assert!(document
            .warning_messages()
            .iter()
            .any(|warning| warning.contains("legacy PRS session")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn current_document_decodes_from_uncompressed_bytes() {
        let session = cartoon_session_with_restore();
        let document = PrsDocumentRef {
            prs_format_version: PRS_FORMAT_VERSION,
            producer: PRS_PRODUCER,
            producer_version: PRS_PRODUCER_VERSION,
            session: &session,
        };
        let data = rmp_serde::to_vec_named(&document).unwrap();

        let decoded = decode_prs_document(data).unwrap();

        assert_eq!(decoded.prs_format_version, PRS_FORMAT_VERSION);
        assert_eq!(decoded.producer.as_deref(), Some(PRS_PRODUCER));
        assert!(decoded.session.registry.get_molecule("mol").is_some());
    }

    #[test]
    fn legacy_named_line_settings_load_with_default_width() {
        assert_legacy_line_settings_load(true);
    }

    #[test]
    fn legacy_positional_line_settings_load_with_default_width() {
        assert_legacy_line_settings_load(false);
    }

    fn assert_legacy_line_settings_load(named: bool) {
        // Before PR #35, LineSettings contained only color. Keep that historical
        // shape independent of the new width.
        #[derive(Serialize)]
        struct LegacyLineSettings {
            color: ColorValue,
        }
        let color = ColorValue::rgb(24, 96, 192);
        let legacy = LegacyLineSettings { color };
        let bytes = if named {
            rmp_serde::to_vec_named(&legacy).unwrap()
        } else {
            rmp_serde::to_vec(&legacy).unwrap()
        };
        let old_line = rmpv::decode::read_value(&mut Cursor::new(bytes)).unwrap();

        for raw_session in [false, true] {
            let mut session = cartoon_session_with_restore();
            session.settings.cartoon.power = 4.25;
            let mut value = if named {
                named_test_document(&session)
            } else {
                positional_test_document(&session)
            };
            let payload = session_value_mut(&mut value).unwrap();
            if named {
                let settings = test_map_field_mut(payload, "settings");
                *test_map_field_mut(settings, "line") = old_line.clone();
            } else {
                let session = payload.as_array_mut_for_test();
                // Historical Session.settings and Settings.line positions.
                session[6].as_array_mut_for_test()[14] = old_line.clone();
            }
            if raw_session {
                value = session_value_mut(&mut value).unwrap().clone();
            }

            let (dir, path) = temp_prs_path(if named {
                "old_line_named"
            } else {
                "old_line_positional"
            });
            write_prs_bytes(&path, &encode_test_value(&value)).unwrap();
            let loaded = load_prs_document(&path).expect("pre-width PRS must load");
            assert_eq!(loaded.session.settings.line.width, 1.0);
            assert_eq!(loaded.session.settings.line.color, color);
            assert_eq!(loaded.session.settings.cartoon.power, 4.25);
            let object = loaded.session.registry.get_molecule("mol").unwrap();
            assert!(object.overrides().is_none());
            assert_eq!(
                loaded.prs_format_version,
                if raw_session {
                    1
                } else if named {
                    PRS_FORMAT_VERSION
                } else {
                    8
                }
            );

            // Re-saving a migrated session must not change its color or width.
            save_prs(&loaded.session, &path).unwrap();
            let reloaded = load_prs(&path).unwrap();
            assert_eq!(reloaded.settings.line.width, 1.0);
            assert_eq!(reloaded.settings.line.color, color);
            assert!(reloaded
                .registry
                .get_molecule("mol")
                .unwrap()
                .overrides()
                .is_none());
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn legacy_line_overrides_load_without_setting_a_width() {
        for named in [true, false] {
            let mut session = cartoon_session_with_restore();
            session.settings.line.width = 7.0;
            session
                .registry
                .get_molecule_mut("mol")
                .unwrap()
                .get_or_create_overrides()
                .cartoon
                .power = Some(4.25);
            let mut value = if named {
                named_test_document(&session)
            } else {
                positional_test_document(&session)
            };
            if named {
                let registry = test_registry_value_mut(&mut value);
                let owners = test_map_field_mut(registry, "molecules").as_array_mut_for_test();
                let snapshot = &mut owners[0].as_array_mut_for_test()[1];
                let overrides = test_map_field_mut(snapshot, "overrides");
                *test_map_field_mut(overrides, "line") = Value::Map(vec![]);
            } else {
                let session = session_value_mut(&mut value)
                    .unwrap()
                    .as_array_mut_for_test();
                let owners = session[0].as_array_mut_for_test()[0].as_array_mut_for_test();
                let snapshot = owners[0].as_array_mut_for_test()[1].as_array_mut_for_test();
                // Before PR #35, LineOverrides was an empty struct.
                snapshot[3].as_array_mut_for_test()[6] = Value::Array(vec![]);
            }
            let loaded = decode_prs_document(encode_test_value(&value))
                .expect("pre-width object overrides must load");
            let overrides = loaded
                .session
                .registry
                .get_molecule("mol")
                .unwrap()
                .overrides()
                .unwrap();
            assert_eq!(overrides.line.width, None);
            assert_eq!(overrides.cartoon.power, Some(4.25));
            let resolved = patinae_settings::ResolvedSettings::resolve(
                &loaded.session.settings,
                Some(overrides),
            );
            assert_eq!(resolved.line.width, 7.0);
        }
    }

    #[test]
    fn current_line_settings_and_overrides_survive_both_prs_formats() {
        let mut session = cartoon_session_with_restore();
        session.settings.line.width = 17.0;
        session.settings.line.color = ColorValue::rgb(24, 96, 192);
        session
            .registry
            .get_molecule_mut("mol")
            .unwrap()
            .get_or_create_overrides()
            .line
            .width = Some(9.0);
        for value in [
            named_test_document(&session),
            positional_test_document(&session),
        ] {
            let loaded = decode_prs_document(encode_test_value(&value)).unwrap();
            assert_eq!(loaded.session.settings.line.width, 17.0);
            assert_eq!(
                loaded.session.settings.line.color,
                session.settings.line.color
            );
            assert_eq!(
                loaded
                    .session
                    .registry
                    .get_molecule("mol")
                    .unwrap()
                    .overrides()
                    .unwrap()
                    .line
                    .width,
                Some(9.0)
            );
        }
    }

    #[test]
    fn legacy_line_width_migration_runs_after_color_migration() {
        let mut value = named_test_document(&Session::new());
        *test_map_field_mut(&mut value, "prs_format_version") = Value::from(6);
        let settings = test_map_field_mut(test_map_field_mut(&mut value, "session"), "settings");
        // An untagged named color triggers the v6 migration; the positional line
        // group must retain its historical color index until that migration ends.
        *test_map_field_mut(test_map_field_mut(settings, "stick"), "color") = Value::from(0x1860c0);
        *test_map_field_mut(settings, "line") = Value::Array(vec![Value::from(0x1860c0)]);
        let loaded = decode_prs_document(encode_test_value(&value)).unwrap();
        assert_eq!(loaded.session.settings.line.width, 1.0);
        assert_eq!(
            loaded.session.settings.line.color,
            ColorValue::rgb(24, 96, 192)
        );
    }

    #[test]
    fn legacy_named_and_positional_documents_default_recent_fields() {
        for named in [true, false] {
            let session = Session::new();
            let mut value = if named {
                named_test_document(&session)
            } else {
                positional_test_document(&session)
            };
            strip_recent_fields(&mut value);
            let mut legacy_bytes = Vec::new();
            rmpv::encode::write_value(&mut legacy_bytes, &value).unwrap();

            let decoded = decode_prs_document(legacy_bytes).unwrap();

            assert_eq!(
                decoded.prs_format_version,
                if named { PRS_FORMAT_VERSION } else { 8 }
            );
            assert!(decoded.session.recent_atoms.is_empty());
            assert_eq!(decoded.session.settings.behavior.max_recent_picks, -1);
        }
    }

    fn strip_recent_fields(root: &mut Value) {
        let session = session_value_mut(root).unwrap();
        match session {
            Value::Map(session_fields) => {
                session_fields.retain(|(key, _)| key.as_str() != Some("recent_atoms"));
                let settings = session_fields
                    .iter_mut()
                    .find(|(key, _)| key.as_str() == Some("settings"))
                    .map(|(_, value)| value)
                    .unwrap();
                let Value::Map(setting_fields) = settings else {
                    panic!("named Settings must be a map");
                };
                let behavior = setting_fields
                    .iter_mut()
                    .find(|(key, _)| key.as_str() == Some("behavior"))
                    .map(|(_, value)| value)
                    .unwrap();
                let Value::Map(behavior_fields) = behavior else {
                    panic!("named BehaviorSettings must be a map");
                };
                behavior_fields.retain(|(key, _)| key.as_str() != Some("max_recent_picks"));
            }
            Value::Array(session_fields) => {
                assert_eq!(session_fields.len(), 12);
                session_fields.pop();
                let Value::Array(setting_fields) = &mut session_fields[6] else {
                    panic!("positional Settings must be an array");
                };
                let Value::Array(behavior_fields) = &mut setting_fields[4] else {
                    panic!("positional BehaviorSettings must be an array");
                };
                assert_eq!(behavior_fields.len(), 6);
                behavior_fields.pop();
            }
            _ => panic!("Session must be a map or array"),
        }
    }

    #[test]
    fn label_objects_round_trip_without_reviving_orphaned_anchors() {
        let mut session = cartoon_session_with_restore();
        let atom_index = patinae_mol::AtomIndex(0);
        session.registry.add(LabelObject::with_entities(
            "labels",
            vec![
                LabelEntity::new(AtomAnchor::new("mol", atom_index), "first"),
                LabelEntity::new(AtomAnchor::new("mol", atom_index), "duplicate"),
            ],
        ));
        let mut measurement = MeasurementObject::new("distance", MeasurementKind::Distance);
        measurement
            .add_entry(MeasurementEntry::new(vec![
                MeasurementAnchor::new("mol", atom_index),
                MeasurementAnchor::new("mol", atom_index),
            ]))
            .unwrap();
        session.registry.add(measurement);
        session.registry.remove("mol");
        let mut replacement = ObjectMolecule::new("mol");
        replacement.add_atom(Atom::new("CA", Element::Carbon));
        session.registry.add(MoleculeObject::from_raw(replacement));
        let bytes = rmp_serde::to_vec_named(&PrsDocumentRef {
            prs_format_version: PRS_FORMAT_VERSION,
            producer: PRS_PRODUCER,
            producer_version: PRS_PRODUCER_VERSION,
            session: &session,
        })
        .unwrap();

        let decoded = decode_prs_document(bytes).unwrap();
        let labels = decoded.session.registry.get_label("labels").unwrap();

        assert_eq!(labels.len(), 2);
        assert!(labels
            .entities()
            .iter()
            .all(|entity| entity.anchor().is_orphaned()));
        assert!(decoded
            .session
            .registry
            .get_measurement("distance")
            .unwrap()
            .entries()[0]
            .anchors
            .iter()
            .all(AtomAnchor::is_orphaned));
    }

    #[test]
    fn legacy_atom_labels_migrate_once_in_registry_and_atom_order() {
        let mut session = Session::new();
        session.registry.add(GroupObject::new("label01"));
        session.registry.add(LabelObject::new("label02"));
        for source_name in ["first", "second"] {
            let mut molecule = ObjectMolecule::new(source_name);
            let first = molecule.add_atom(Atom::new("CA", Element::Carbon));
            let second = molecule.add_atom(Atom::new("CB", Element::Carbon));
            molecule.get_atom_mut(first).unwrap().repr.label = format!("{source_name}-visible");
            molecule
                .get_atom_mut(first)
                .unwrap()
                .repr
                .visible_reps
                .set_visible(RepMask::LABELS);
            molecule.get_atom_mut(second).unwrap().repr.label = format!("{source_name}-hidden");
            let mut object = MoleculeObject::from_raw(molecule);
            object.state_mut().visible_reps.set_visible(RepMask::LABELS);
            object.state_mut().draw_reps.set_visible(RepMask::LABELS);
            session.registry.add(object);
        }
        let document = PrsDocumentRef {
            prs_format_version: PRS_FORMAT_VERSION,
            producer: PRS_PRODUCER,
            producer_version: PRS_PRODUCER_VERSION,
            session: &session,
        };
        let bytes = rmp_serde::to_vec_named(&document).unwrap();

        let decoded = decode_prs_document(bytes).unwrap();

        let names = decoded.session.registry.names().collect::<Vec<_>>();
        assert_eq!(names[names.len() - 2..], ["label03", "label04"]);
        for (label_name, source_name) in [("label03", "first"), ("label04", "second")] {
            let labels = decoded.session.registry.get_label(label_name).unwrap();
            assert_eq!(
                labels
                    .entities()
                    .iter()
                    .map(LabelEntity::text)
                    .collect::<Vec<_>>(),
                [
                    format!("{source_name}-visible"),
                    format!("{source_name}-hidden")
                ]
            );
            assert_eq!(labels.entities()[0].presentation().visible(), Some(true));
            assert_eq!(labels.entities()[1].presentation().visible(), Some(false));
            let molecule = decoded.session.registry.get_molecule(source_name).unwrap();
            assert!(molecule
                .molecule()
                .atoms()
                .all(|atom| atom.repr.label.is_empty()));
        }

        let saved_again = rmp_serde::to_vec_named(&PrsDocumentRef {
            prs_format_version: PRS_FORMAT_VERSION,
            producer: PRS_PRODUCER,
            producer_version: PRS_PRODUCER_VERSION,
            session: &decoded.session,
        })
        .unwrap();
        let loaded_again = decode_prs_document(saved_again).unwrap();
        assert_eq!(
            loaded_again
                .session
                .registry
                .names()
                .filter(|name| loaded_again.session.registry.get_label(name).is_some())
                .collect::<Vec<_>>(),
            ["label02", "label03", "label04"]
        );
    }

    #[test]
    fn historical_positional_v2_settings_insert_measurement_defaults() {
        let mut session = Session::new();
        session.settings.cartoon.power = 4.25;
        session.settings.ui.selection_width = 2.5;
        session.settings.ui.orthoscopic = true;
        let mut value = positional_test_document(&session);
        let document = value.as_array_mut_for_test();
        document[0] = Value::from(2_u64);
        let session = document[3].as_array_mut_for_test();
        let registry = session[0].as_array_mut_for_test();
        assert_eq!(registry.len(), 11);
        registry.pop();
        registry.pop();
        assert_eq!(registry.len(), 9);
        let settings = session[6].as_array_mut_for_test();
        assert_eq!(settings.len(), 18);
        settings.remove(7);
        assert_eq!(settings.len(), 17);

        let decoded = decode_prs_document(encode_test_value(&value)).unwrap();

        assert_eq!(decoded.prs_format_version, 2);
        assert_eq!(decoded.session.settings.cartoon.power, 4.25);
        assert_eq!(decoded.session.settings.ui.selection_width, 2.5);
        assert!(decoded.session.settings.ui.orthoscopic);
        assert_eq!(decoded.session.settings.measurement.dash_length, 0.15);
        assert_eq!(decoded.session.settings.measurement.label_size, 14.0);
    }

    #[test]
    fn current_v3_rejects_unknown_registry_and_invalid_annotation_data() {
        let session = cartoon_session_with_restore();
        let mut unknown_registry = named_test_document(&session);
        *test_map_field_mut(&mut unknown_registry, "prs_format_version") = Value::from(3);
        let Value::Map(fields) = test_registry_value_mut(&mut unknown_registry) else {
            panic!("registry must be named");
        };
        fields.push((Value::from("unexpected"), Value::Nil));
        assert!(matches!(
            decode_prs_document(encode_test_value(&unknown_registry)),
            Err(PrsError::InvalidData(_))
        ));

        let mut session = cartoon_session_with_restore();
        session.registry.add(LabelObject::with_entities(
            "labels",
            vec![LabelEntity::new(
                AtomAnchor::new("mol", patinae_mol::AtomIndex(0)),
                "CA",
            )],
        ));
        let positional = positional_test_document(&session);
        let mut invalid_anchor = positional.clone();
        first_test_label_anchor_mut(&mut invalid_anchor)[1] = Value::from(u32::MAX as u64);
        assert!(matches!(
            decode_prs_document(encode_test_value(&invalid_anchor)),
            Err(PrsError::InvalidData(_))
        ));

        let mut non_integer_anchor = positional.clone();
        first_test_label_anchor_mut(&mut non_integer_anchor)[1] = Value::F32(1.5);
        assert!(matches!(
            decode_prs_document(encode_test_value(&non_integer_anchor)),
            Err(PrsError::InvalidData(_))
        ));

        let mut truncated = positional;
        let document = truncated.as_array_mut_for_test();
        let session = document[3].as_array_mut_for_test();
        let registry = session[0].as_array_mut_for_test();
        let owners = registry[REGISTRY_LABELS_INDEX].as_array_mut_for_test();
        let owner = owners[0].as_array_mut_for_test();
        owner[1].as_array_mut_for_test().pop();

        assert!(matches!(
            decode_prs_document(encode_test_value(&truncated)),
            Err(PrsError::InvalidData(_))
        ));
    }

    #[test]
    fn corrupt_current_file_is_not_modified_when_staging_fails() {
        let mut session = cartoon_session_with_restore();
        session.registry.add(LabelObject::with_entities(
            "labels",
            vec![LabelEntity::new(
                AtomAnchor::new("mol", patinae_mol::AtomIndex(0)),
                "CA",
            )],
        ));
        let mut value = positional_test_document(&session);
        first_test_label_anchor_mut(&mut value)[1] = Value::from(u32::MAX as u64);
        let payload = encode_test_value(&value);
        let (dir, path) = temp_prs_path("corrupt_unchanged");
        write_prs_bytes(&path, &payload).unwrap();
        let before = fs::read(&path).unwrap();

        assert!(load_prs_document(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);

        let _ = fs::remove_dir_all(&dir);
    }

    fn named_test_document(session: &Session) -> Value {
        let bytes = rmp_serde::to_vec_named(&PrsDocumentRef {
            prs_format_version: PRS_FORMAT_VERSION,
            producer: PRS_PRODUCER,
            producer_version: PRS_PRODUCER_VERSION,
            session,
        })
        .unwrap();
        let mut cursor = Cursor::new(bytes);
        rmpv::decode::read_value(&mut cursor).unwrap()
    }

    pub(super) fn positional_test_document(session: &Session) -> Value {
        positional_fixture(
            &(8u32, PRS_PRODUCER, PRS_PRODUCER_VERSION, session),
            &session.settings.ui,
        )
    }

    fn positional_fixture(document: &impl Serialize, ui: &UiSettings) -> Value {
        let bytes = rmp_serde::to_vec(document).unwrap();
        let mut document = rmpv::decode::read_value(&mut &bytes[..]).unwrap();
        let session = session_value_mut(&mut document).unwrap();
        let settings = optional_struct_field_mut(session, "settings", 6).unwrap();
        // The old UI record stored antialias before selection_width and had no HUD.
        *optional_struct_field_mut(settings, "ui", 1).unwrap() = settings_tree(&(
            ui.theme,
            ui.mouse_selection_mode,
            ui.mouse_wheel_scale,
            4, // antialias
            ui.selection_width,
            ui.transparent_panels,
            ui.opaque_background,
            ui.orthoscopic,
        ))
        .unwrap();
        // Positional sessions predate ribbon transparency. Color followed radius
        // in global settings, and radius was the last object override.
        optional_struct_field_mut(settings, "ribbon", 13)
            .unwrap()
            .as_array_mut_for_test()
            .remove(5);
        let registry = optional_struct_field_mut(session, "registry", 0).unwrap();
        for (collection, index, overrides_index) in [("molecules", 0, 3), ("maps", 2, 8)] {
            let owners = optional_struct_field_mut(registry, collection, index).unwrap();
            for owner in owners.as_array_mut_for_test() {
                let snapshot = &mut owner.as_array_mut_for_test()[1];
                let overrides =
                    optional_struct_field_mut(snapshot, "overrides", overrides_index).unwrap();
                if let Some(ribbon) = optional_struct_field_mut(overrides, "ribbon", 5) {
                    ribbon.as_array_mut_for_test().remove(5);
                }
            }
        }
        document
    }

    pub(super) fn encode_test_value(value: &Value) -> Vec<u8> {
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, value).unwrap();
        bytes
    }

    fn test_registry_value_mut(document: &mut Value) -> &mut Value {
        let session = test_map_field_mut(document, "session");
        test_map_field_mut(session, "registry")
    }

    fn first_test_label_anchor_mut(document: &mut Value) -> &mut Vec<Value> {
        let document = document.as_array_mut_for_test();
        let session = document[3].as_array_mut_for_test();
        let registry = session[0].as_array_mut_for_test();
        let owners = registry[REGISTRY_LABELS_INDEX].as_array_mut_for_test();
        let owner = owners[0].as_array_mut_for_test();
        let snapshot = owner[1].as_array_mut_for_test();
        let entities = snapshot[1].as_array_mut_for_test();
        let entity = entities[0].as_array_mut_for_test();
        entity[0].as_array_mut_for_test()
    }

    pub(super) fn test_map_field_mut<'a>(value: &'a mut Value, name: &str) -> &'a mut Value {
        let Value::Map(fields) = value else {
            panic!("value must be a map");
        };
        fields
            .iter_mut()
            .find(|(key, _)| key.as_str() == Some(name))
            .map(|(_, value)| value)
            .unwrap()
    }

    trait TestValueExt {
        fn as_array_mut_for_test(&mut self) -> &mut Vec<Value>;
    }

    impl TestValueExt for Value {
        fn as_array_mut_for_test(&mut self) -> &mut Vec<Value> {
            let Value::Array(fields) = self else {
                panic!("value must be an array");
            };
            fields
        }
    }

    #[test]
    fn producer_version_warning_detects_newer_semver_core() {
        assert!(version_is_newer("0.10.0", "0.9.9"));
        assert!(version_is_newer("1.0.0-alpha.1", "0.9.9"));
        assert!(!version_is_newer("0.4.1", "0.4.1"));
        assert!(!version_is_newer("0.4.1+local", "0.4.1"));
        assert!(!version_is_newer("0.4.0", "0.4.1"));
        assert!(!version_is_newer("not-a-version", "0.4.1"));
    }

    #[test]
    fn warning_messages_detect_newer_producer_version() {
        let document = PrsDocument {
            prs_format_version: PRS_FORMAT_VERSION,
            producer: Some(PRS_PRODUCER.to_string()),
            producer_version: Some("999.0.0".to_string()),
            skipped_fields: false,
            session: Session::new(),
        };

        assert!(document.warning_messages().iter().any(|warning| {
            warning.contains("newer Patinae version 999.0.0")
                && warning.contains(PRS_PRODUCER_VERSION)
        }));
    }

    #[derive(Serialize)]
    struct LegacyObjectState {
        enabled: bool,
        color: ColorValue,
        visible_reps: RepMask,
        draw_reps: Option<RepMask>,
        #[serde(with = "patinae_scene::serde_helpers::mat4_serde")]
        transform: Mat4,
    }

    #[derive(Serialize)]
    struct LegacyMoleculeObjectSnapshot {
        molecule: ObjectMolecule,
        state: LegacyObjectState,
        display_state: usize,
        overrides: Option<ObjectOverrides>,
        surface_quality: i32,
    }

    #[derive(Serialize)]
    struct LegacyObjectRegistrySnapshot {
        molecules: Vec<(String, LegacyMoleculeObjectSnapshot)>,
        groups: Vec<(String, GroupObject)>,
        render_order: Vec<String>,
        object_states: Vec<(String, LegacyObjectState)>,
        render_ids: Vec<(String, u32)>,
        next_render_id: u32,
        next_id: u32,
        generation: u64,
    }

    /// PRS v2 positional registry layout. `measurements` must remain a
    /// trailing field in the current snapshot so this nine-field sequence
    /// continues to decode with an empty default.
    #[derive(Serialize)]
    struct LegacyV2ObjectRegistrySnapshot {
        molecules: Vec<(String, LegacyMoleculeObjectSnapshot)>,
        groups: Vec<(String, GroupObject)>,
        maps: Vec<(String, ())>,
        render_order: Vec<String>,
        object_states: Vec<(String, LegacyObjectState)>,
        render_ids: Vec<(String, u32)>,
        next_render_id: u32,
        next_id: u32,
        generation: u64,
    }

    /// Selections as older files stored them: expressions without membership.
    #[derive(Serialize, Default)]
    struct LegacySelections<'a> {
        selections: std::collections::BTreeMap<&'a str, LegacySelection<'a>>,
    }

    #[derive(Serialize)]
    struct LegacySelection<'a> {
        expression: &'a str,
        visible: bool,
    }

    #[derive(Serialize)]
    struct LegacySessionRef<'a> {
        registry: LegacyObjectRegistrySnapshot,
        camera: &'a Camera,
        selections: LegacySelections<'a>,
        scenes: &'a SceneManager,
        views: &'a ViewManager,
        movie: &'a patinae_scene::Movie,
        settings: &'a Settings,
        named_palette: &'a patinae_scene::NamedPalette,
        palette: &'a patinae_scene::ThemedPalette,
        clear_color: [f32; 3],
        clear_color_set: bool,
    }

    #[derive(Serialize)]
    struct VersionTwoDocumentRef<'a> {
        prs_format_version: u32,
        producer: &'static str,
        producer_version: &'static str,
        session: LegacySessionRef<'a>,
    }

    #[derive(Serialize)]
    struct LegacyV2SessionRef<'a> {
        registry: LegacyV2ObjectRegistrySnapshot,
        camera: &'a Camera,
        selections: LegacySelections<'a>,
        scenes: &'a SceneManager,
        views: &'a ViewManager,
        movie: &'a patinae_scene::Movie,
        settings: &'a Settings,
        named_palette: &'a patinae_scene::NamedPalette,
        palette: &'a patinae_scene::ThemedPalette,
        clear_color: [f32; 3],
        clear_color_set: bool,
    }

    #[derive(Serialize)]
    struct PositionalVersionTwoDocumentRef<'a> {
        prs_format_version: u32,
        producer: &'static str,
        producer_version: &'static str,
        session: LegacyV2SessionRef<'a>,
    }

    fn legacy_cartoon_state() -> LegacyObjectState {
        LegacyObjectState {
            enabled: true,
            color: ColorValue::default(),
            visible_reps: RepMask::CARTOON,
            draw_reps: Some(RepMask::NONE),
            transform: Mat4::new_identity(),
        }
    }

    #[test]
    fn legacy_object_state_sequence_defaults_restore_mask_to_none() {
        let data = rmp_serde::to_vec(&legacy_cartoon_state()).unwrap();
        let state: patinae_scene::ObjectState = rmp_serde::from_slice(&data).unwrap();

        assert!(state.visible_reps.is_visible(RepMask::CARTOON));
        assert!(!state.draw_reps.is_visible(RepMask::CARTOON));
        assert_eq!(state.draw_mask_restorable_reps, RepMask::NONE);
    }

    #[test]
    fn legacy_raw_session_object_state_defaults_restore_mask_to_none() {
        let mut mol = ObjectMolecule::new("legacy");
        mol.add_atom(Atom::new("CA", Element::Carbon));
        mol.add_coord_set(CoordSet::from_vec3(&[Vec3::new(0.0, 0.0, 0.0)]));
        let legacy_registry = LegacyObjectRegistrySnapshot {
            molecules: vec![(
                "legacy".to_string(),
                LegacyMoleculeObjectSnapshot {
                    molecule: mol,
                    state: legacy_cartoon_state(),
                    display_state: 0,
                    overrides: None,
                    surface_quality: 0,
                },
            )],
            groups: Vec::new(),
            render_order: vec!["legacy".to_string()],
            object_states: vec![("legacy".to_string(), legacy_cartoon_state())],
            render_ids: Vec::new(),
            next_render_id: 1,
            next_id: 1,
            generation: 0,
        };
        let base = Session::new();
        let legacy_session = LegacySessionRef {
            registry: legacy_registry,
            camera: &base.camera,
            selections: LegacySelections::default(),
            scenes: &base.scenes,
            views: &base.views,
            movie: &base.movie,
            settings: &base.settings,
            named_palette: &base.named_palette,
            palette: &base.palette,
            clear_color: base.clear_color,
            clear_color_set: base.clear_color_set,
        };
        let (dir, path) = temp_prs_path("legacy_restore_flag");
        let data = rmp_serde::to_vec_named(&legacy_session).unwrap();
        write_prs_bytes(&path, &data).unwrap();

        let document = load_prs_document(&path).unwrap();
        let obj = document.session.registry.get_molecule("legacy").unwrap();

        assert_eq!(document.prs_format_version, PRS_LEGACY_FORMAT_VERSION);
        assert!(obj.visible_reps().is_visible(RepMask::CARTOON));
        assert!(!obj.draw_reps().is_visible(RepMask::CARTOON));
        assert_eq!(obj.draw_mask_restorable_reps(), RepMask::NONE);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_two_document_defaults_measurements_to_empty() {
        let base = Session::new();
        let legacy_session = LegacySessionRef {
            registry: LegacyObjectRegistrySnapshot {
                molecules: Vec::new(),
                groups: Vec::new(),
                render_order: Vec::new(),
                object_states: Vec::new(),
                render_ids: Vec::new(),
                next_render_id: 1,
                next_id: 1,
                generation: 0,
            },
            camera: &base.camera,
            selections: LegacySelections::default(),
            scenes: &base.scenes,
            views: &base.views,
            movie: &base.movie,
            settings: &base.settings,
            named_palette: &base.named_palette,
            palette: &base.palette,
            clear_color: base.clear_color,
            clear_color_set: base.clear_color_set,
        };
        let document = VersionTwoDocumentRef {
            prs_format_version: 2,
            producer: PRS_PRODUCER,
            producer_version: PRS_PRODUCER_VERSION,
            session: legacy_session,
        };
        let data = rmp_serde::to_vec_named(&document).unwrap();

        let decoded = decode_prs_document(data).unwrap();

        assert_eq!(decoded.prs_format_version, 2);
        assert!(decoded.session.registry.is_empty());
    }

    #[test]
    fn positional_version_two_registry_defaults_measurements_to_empty() {
        let base = Session::new();
        let mut selections = LegacySelections::default();
        selections.selections.insert(
            "old",
            LegacySelection {
                expression: "missing_object",
                visible: false,
            },
        );
        let legacy_session = LegacyV2SessionRef {
            registry: LegacyV2ObjectRegistrySnapshot {
                molecules: Vec::new(),
                groups: Vec::new(),
                maps: Vec::new(),
                render_order: Vec::new(),
                object_states: Vec::new(),
                render_ids: Vec::new(),
                next_render_id: 1,
                next_id: 1,
                generation: 0,
            },
            camera: &base.camera,
            selections,
            scenes: &base.scenes,
            views: &base.views,
            movie: &base.movie,
            settings: &base.settings,
            named_palette: &base.named_palette,
            palette: &base.palette,
            clear_color: base.clear_color,
            clear_color_set: base.clear_color_set,
        };
        let document = PositionalVersionTwoDocumentRef {
            prs_format_version: 2,
            producer: PRS_PRODUCER,
            producer_version: PRS_PRODUCER_VERSION,
            session: legacy_session,
        };
        let value = positional_fixture(&document, &base.settings.ui);
        let decoded = decode_prs_document(encode_test_value(&value)).unwrap();

        assert_eq!(decoded.prs_format_version, 2);
        assert!(decoded.session.registry.is_empty());
        let old = decoded.session.selections.get("old").unwrap();
        assert_eq!(
            (old.expression.as_str(), old.visible),
            ("missing_object", false)
        );
        assert_eq!(old.projections().count(), 0);
    }
}
