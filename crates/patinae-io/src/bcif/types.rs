//! BinaryCIF MessagePack schema types
//!
//! These types map directly to the bCIF MessagePack structure.
//! See: <https://github.com/molstar/BinaryCIF>

use serde::Deserialize;

/// Top-level bCIF file
#[derive(Deserialize)]
#[allow(dead_code)]
pub struct BcifFile {
    #[serde(deserialize_with = "string_or_bin::deserialize")]
    pub version: String,
    #[serde(deserialize_with = "string_or_bin::deserialize")]
    pub encoder: String,
    #[serde(rename = "dataBlocks")]
    pub data_blocks: Vec<BcifDataBlock>,
}

/// A data block (typically one per PDB entry)
#[derive(Deserialize)]
pub struct BcifDataBlock {
    #[serde(deserialize_with = "string_or_bin::deserialize")]
    pub header: String,
    pub categories: Vec<BcifCategory>,
}

/// A CIF category (e.g., _atom_site, _cell, _struct_conf)
#[derive(Deserialize)]
pub struct BcifCategory {
    #[serde(deserialize_with = "string_or_bin::deserialize")]
    pub name: String,
    #[serde(rename = "rowCount")]
    pub row_count: u32,
    pub columns: Vec<BcifColumn>,
}

/// A CIF column within a category
#[derive(Deserialize)]
pub struct BcifColumn {
    #[serde(deserialize_with = "string_or_bin::deserialize")]
    pub name: String,
    pub data: BcifData,
    pub mask: Option<BcifData>,
}

/// Encoded binary data blob
#[derive(Deserialize)]
pub struct BcifData {
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
    pub encoding: Vec<BcifEncoding>,
}

/// An encoding step in the encoding chain.
///
/// Encodings are applied in reverse order during decoding.
#[derive(Clone)]
#[allow(dead_code)]
pub enum BcifEncoding {
    ByteArray {
        data_type: i32,
    },
    FixedPoint {
        factor: f64,
        src_type: i32,
    },
    IntervalQuantization {
        min: f64,
        max: f64,
        num_steps: i32,
        src_type: i32,
    },
    RunLength {
        src_type: i32,
        src_size: i32,
    },
    Delta {
        origin: i64,
        src_type: i32,
    },
    IntegerPacking {
        byte_count: i32,
        src_size: i32,
        is_unsigned: bool,
    },
    StringArray {
        data_encoding: Vec<BcifEncoding>,
        string_data: String,
        offset_encoding: Vec<BcifEncoding>,
        offsets: Vec<u8>,
    },
}

/// Manual Deserialize for BcifEncoding.
///
/// RCSB's bCIF encoder uses MessagePack `bin` format for map keys and the
/// `kind` tag value. `rmp-serde`'s `#[serde(tag = "kind")]` can't match
/// bin-encoded tags, so we deserialize the map manually and dispatch on `kind`.
impl<'de> Deserialize<'de> for BcifEncoding {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_map(EncodingVisitor)
    }
}

/// Visitor that reads a map and dispatches based on the `kind` field.
///
/// Handles map keys encoded as either MessagePack `str` or `bin`.
struct EncodingVisitor;

impl<'de> serde::de::Visitor<'de> for EncodingVisitor {
    type Value = BcifEncoding;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a bCIF encoding map with a 'kind' field")
    }

    fn visit_map<A>(self, mut map: A) -> Result<BcifEncoding, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        use serde::de::Error;

        let mut kind: Option<String> = None;
        // Numeric fields
        let mut data_type: Option<i32> = None;
        let mut factor: Option<f64> = None;
        let mut src_type: Option<i32> = None;
        let mut min: Option<f64> = None;
        let mut max: Option<f64> = None;
        let mut num_steps: Option<i32> = None;
        let mut src_size: Option<i32> = None;
        let mut origin: Option<i64> = None;
        let mut byte_count: Option<i32> = None;
        let mut is_unsigned: Option<bool> = None;
        // StringArray fields
        let mut data_encoding: Option<Vec<BcifEncoding>> = None;
        let mut string_data: Option<String> = None;
        let mut offset_encoding: Option<Vec<BcifEncoding>> = None;
        let mut offsets: Option<Vec<u8>> = None;

        while let Some(key) = map.next_key::<StringOrBin>()? {
            match key.0.as_str() {
                "kind" => kind = Some(map.next_value::<StringOrBin>()?.0),
                "type" => data_type = Some(map.next_value()?),
                "factor" => factor = Some(map.next_value()?),
                "srcType" => src_type = Some(map.next_value()?),
                "min" => min = Some(map.next_value()?),
                "max" => max = Some(map.next_value()?),
                "numSteps" => num_steps = Some(map.next_value()?),
                "srcSize" => src_size = Some(map.next_value()?),
                "origin" => origin = Some(map.next_value()?),
                "byteCount" => byte_count = Some(map.next_value()?),
                "isUnsigned" => is_unsigned = Some(map.next_value()?),
                "dataEncoding" => data_encoding = Some(map.next_value()?),
                "stringData" => string_data = Some(map.next_value::<StringOrBin>()?.0),
                "offsetEncoding" => offset_encoding = Some(map.next_value()?),
                "offsets" => offsets = Some(map.next_value()?),
                _ => {
                    // Skip unknown fields
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }

        let kind = kind.ok_or_else(|| A::Error::missing_field("kind"))?;

        match kind.as_str() {
            "ByteArray" => Ok(BcifEncoding::ByteArray {
                data_type: data_type.ok_or_else(|| A::Error::missing_field("type"))?,
            }),
            "FixedPoint" => Ok(BcifEncoding::FixedPoint {
                factor: factor.ok_or_else(|| A::Error::missing_field("factor"))?,
                src_type: src_type.ok_or_else(|| A::Error::missing_field("srcType"))?,
            }),
            "IntervalQuantization" => Ok(BcifEncoding::IntervalQuantization {
                min: min.ok_or_else(|| A::Error::missing_field("min"))?,
                max: max.ok_or_else(|| A::Error::missing_field("max"))?,
                num_steps: num_steps.ok_or_else(|| A::Error::missing_field("numSteps"))?,
                src_type: src_type.ok_or_else(|| A::Error::missing_field("srcType"))?,
            }),
            "RunLength" => Ok(BcifEncoding::RunLength {
                src_type: src_type.ok_or_else(|| A::Error::missing_field("srcType"))?,
                src_size: src_size.ok_or_else(|| A::Error::missing_field("srcSize"))?,
            }),
            "Delta" => Ok(BcifEncoding::Delta {
                origin: origin.ok_or_else(|| A::Error::missing_field("origin"))?,
                src_type: src_type.ok_or_else(|| A::Error::missing_field("srcType"))?,
            }),
            "IntegerPacking" => Ok(BcifEncoding::IntegerPacking {
                byte_count: byte_count.ok_or_else(|| A::Error::missing_field("byteCount"))?,
                src_size: src_size.ok_or_else(|| A::Error::missing_field("srcSize"))?,
                is_unsigned: is_unsigned.ok_or_else(|| A::Error::missing_field("isUnsigned"))?,
            }),
            "StringArray" => Ok(BcifEncoding::StringArray {
                data_encoding: data_encoding
                    .ok_or_else(|| A::Error::missing_field("dataEncoding"))?,
                string_data: string_data.ok_or_else(|| A::Error::missing_field("stringData"))?,
                offset_encoding: offset_encoding
                    .ok_or_else(|| A::Error::missing_field("offsetEncoding"))?,
                offsets: offsets.ok_or_else(|| A::Error::missing_field("offsets"))?,
            }),
            other => Err(A::Error::unknown_variant(
                other,
                &[
                    "ByteArray",
                    "FixedPoint",
                    "IntervalQuantization",
                    "RunLength",
                    "Delta",
                    "IntegerPacking",
                    "StringArray",
                ],
            )),
        }
    }
}

/// Newtype for deserializing a String from either MessagePack `str` or `bin`.
struct StringOrBin(String);

impl<'de> Deserialize<'de> for StringOrBin {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        string_or_bin::deserialize(deserializer).map(StringOrBin)
    }
}

/// Helper module for deserializing MessagePack str or bin as Rust String.
///
/// Some bCIF encoders (e.g., RCSB's `python-mmcif library`) encode string
/// fields using MessagePack binary (bin) format instead of string (str) format.
/// This visitor accepts both.
mod string_or_bin {
    use serde::de;

    pub fn deserialize<'de, D>(deserializer: D) -> Result<String, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StringOrBytes;

        impl<'de> de::Visitor<'de> for StringOrBytes {
            type Value = String;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a string or byte array")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<String, E> {
                Ok(v.to_owned())
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<String, E> {
                Ok(v)
            }

            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<String, E> {
                String::from_utf8(v.to_vec()).map_err(E::custom)
            }

            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<String, E> {
                String::from_utf8(v).map_err(E::custom)
            }
        }

        deserializer.deserialize_any(StringOrBytes)
    }
}

/// Helper module for deserializing MessagePack binary data as `Vec<u8>`.
///
/// MessagePack binary (bin) format must be deserialized with serde_bytes
/// to avoid being interpreted as a sequence of integers.
mod serde_bytes {
    use serde::Deserialize;

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // rmp-serde deserializes MessagePack bin as bytes when target is Vec<u8>
        Vec::<u8>::deserialize(deserializer)
    }
}

#[cfg(test)]
use serde::Serialize;

#[cfg(test)]
const TYPE_INT32: i32 = 3;

#[cfg(test)]
const TYPE_FLOAT32: i32 = 32;

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct AtomRow {
    pub(crate) group: &'static str,
    pub(crate) id: i32,
    pub(crate) element: &'static str,
    pub(crate) atom: &'static str,
    pub(crate) resn: &'static str,
    pub(crate) chain: &'static str,
    pub(crate) resv: i32,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) z: f32,
    pub(crate) model: i32,
}

#[cfg(test)]
pub(crate) fn atom_row(
    id: i32,
    atom: &'static str,
    resn: &'static str,
    chain: &'static str,
    x: f32,
    model: i32,
) -> AtomRow {
    AtomRow {
        group: "ATOM",
        id,
        element: atom.chars().next().map_or("X", element_from_atom_name),
        atom,
        resn,
        chain,
        resv: 1,
        x,
        y: 0.0,
        z: 0.0,
        model,
    }
}

#[cfg(test)]
fn element_from_atom_name(ch: char) -> &'static str {
    match ch {
        'C' => "C",
        'N' => "N",
        'O' => "O",
        'H' => "H",
        _ => "X",
    }
}

#[cfg(test)]
pub(crate) fn atom_site_block(header: &str, rows: &[AtomRow]) -> BcifDataBlock {
    let columns = vec![
        string_column("group_PDB", rows.iter().map(|row| row.group)),
        int_column("id", rows.iter().map(|row| row.id)),
        string_column("type_symbol", rows.iter().map(|row| row.element)),
        string_column("label_atom_id", rows.iter().map(|row| row.atom)),
        string_column("label_comp_id", rows.iter().map(|row| row.resn)),
        string_column("label_asym_id", rows.iter().map(|row| row.chain)),
        int_column("label_seq_id", rows.iter().map(|row| row.resv)),
        float_column("Cartn_x", rows.iter().map(|row| row.x)),
        float_column("Cartn_y", rows.iter().map(|row| row.y)),
        float_column("Cartn_z", rows.iter().map(|row| row.z)),
        int_column("pdbx_PDB_model_num", rows.iter().map(|row| row.model)),
    ];

    BcifDataBlock {
        header: header.to_string(),
        categories: vec![BcifCategory {
            name: "_atom_site".to_string(),
            row_count: rows.len() as u32,
            columns,
        }],
    }
}

#[cfg(test)]
pub(crate) fn bcif_file(blocks: Vec<BcifDataBlock>) -> BcifFile {
    BcifFile {
        version: "0.3".to_string(),
        encoder: "patinae-io tests".to_string(),
        data_blocks: blocks,
    }
}

#[cfg(test)]
pub(crate) fn encode_bcif_file(blocks: &[BcifDataBlock]) -> Vec<u8> {
    let file = TestBcifFile {
        version: "0.3".to_string(),
        encoder: "patinae-io tests".to_string(),
        data_blocks: blocks.iter().map(TestBcifDataBlock::from).collect(),
    };
    rmp_serde::to_vec_named(&file).expect("test bCIF fixture should serialize")
}

#[cfg(test)]
pub(crate) fn int_column(name: &str, values: impl Iterator<Item = i32>) -> BcifColumn {
    BcifColumn {
        name: name.to_string(),
        data: BcifData {
            data: i32_bytes(values),
            encoding: vec![BcifEncoding::ByteArray {
                data_type: TYPE_INT32,
            }],
        },
        mask: None,
    }
}

#[cfg(test)]
pub(crate) fn float_column(name: &str, values: impl Iterator<Item = f32>) -> BcifColumn {
    BcifColumn {
        name: name.to_string(),
        data: BcifData {
            data: f32_bytes(values),
            encoding: vec![BcifEncoding::ByteArray {
                data_type: TYPE_FLOAT32,
            }],
        },
        mask: None,
    }
}

#[cfg(test)]
pub(crate) fn string_column<'a>(name: &str, values: impl Iterator<Item = &'a str>) -> BcifColumn {
    let mut table: Vec<&'a str> = Vec::new();
    let mut indices = Vec::new();

    for value in values {
        let idx = table
            .iter()
            .position(|known| *known == value)
            .unwrap_or_else(|| {
                table.push(value);
                table.len() - 1
            });
        indices.push(idx as i32);
    }

    let mut string_data = String::new();
    let mut offsets = Vec::with_capacity(table.len() + 1);
    offsets.push(0);
    for value in table {
        string_data.push_str(value);
        offsets.push(string_data.len() as i32);
    }

    BcifColumn {
        name: name.to_string(),
        data: BcifData {
            data: i32_bytes(indices.into_iter()),
            encoding: vec![BcifEncoding::StringArray {
                data_encoding: vec![BcifEncoding::ByteArray {
                    data_type: TYPE_INT32,
                }],
                string_data,
                offset_encoding: vec![BcifEncoding::ByteArray {
                    data_type: TYPE_INT32,
                }],
                offsets: i32_bytes(offsets.into_iter()),
            }],
        },
        mask: None,
    }
}

#[cfg(test)]
fn i32_bytes(values: impl Iterator<Item = i32>) -> Vec<u8> {
    values.flat_map(i32::to_le_bytes).collect()
}

#[cfg(test)]
fn f32_bytes(values: impl Iterator<Item = f32>) -> Vec<u8> {
    values.flat_map(f32::to_le_bytes).collect()
}

#[cfg(test)]
#[derive(Serialize)]
struct TestBcifFile {
    version: String,
    encoder: String,
    #[serde(rename = "dataBlocks")]
    data_blocks: Vec<TestBcifDataBlock>,
}

#[cfg(test)]
#[derive(Serialize)]
struct TestBcifDataBlock {
    header: String,
    categories: Vec<TestBcifCategory>,
}

#[cfg(test)]
impl From<&BcifDataBlock> for TestBcifDataBlock {
    fn from(block: &BcifDataBlock) -> Self {
        Self {
            header: block.header.clone(),
            categories: block
                .categories
                .iter()
                .map(TestBcifCategory::from)
                .collect(),
        }
    }
}

#[cfg(test)]
#[derive(Serialize)]
struct TestBcifCategory {
    name: String,
    #[serde(rename = "rowCount")]
    row_count: u32,
    columns: Vec<TestBcifColumn>,
}

#[cfg(test)]
impl From<&BcifCategory> for TestBcifCategory {
    fn from(category: &BcifCategory) -> Self {
        Self {
            name: category.name.clone(),
            row_count: category.row_count,
            columns: category.columns.iter().map(TestBcifColumn::from).collect(),
        }
    }
}

#[cfg(test)]
#[derive(Serialize)]
struct TestBcifColumn {
    name: String,
    data: TestBcifData,
    mask: Option<TestBcifData>,
}

#[cfg(test)]
impl From<&BcifColumn> for TestBcifColumn {
    fn from(column: &BcifColumn) -> Self {
        Self {
            name: column.name.clone(),
            data: TestBcifData::from(&column.data),
            mask: column.mask.as_ref().map(TestBcifData::from),
        }
    }
}

#[cfg(test)]
#[derive(Serialize)]
struct TestBcifData {
    data: Vec<u8>,
    encoding: Vec<TestBcifEncoding>,
}

#[cfg(test)]
impl From<&BcifData> for TestBcifData {
    fn from(data: &BcifData) -> Self {
        Self {
            data: data.data.clone(),
            encoding: data.encoding.iter().map(TestBcifEncoding::from).collect(),
        }
    }
}

#[cfg(test)]
#[derive(Serialize)]
#[serde(untagged)]
enum TestBcifEncoding {
    ByteArray {
        kind: &'static str,
        #[serde(rename = "type")]
        data_type: i32,
    },
    StringArray {
        kind: &'static str,
        #[serde(rename = "dataEncoding")]
        data_encoding: Vec<TestBcifEncoding>,
        #[serde(rename = "stringData")]
        string_data: String,
        #[serde(rename = "offsetEncoding")]
        offset_encoding: Vec<TestBcifEncoding>,
        offsets: Vec<u8>,
    },
}

#[cfg(test)]
impl From<&BcifEncoding> for TestBcifEncoding {
    fn from(encoding: &BcifEncoding) -> Self {
        match encoding {
            BcifEncoding::ByteArray { data_type } => TestBcifEncoding::ByteArray {
                kind: "ByteArray",
                data_type: *data_type,
            },
            BcifEncoding::StringArray {
                data_encoding,
                string_data,
                offset_encoding,
                offsets,
            } => TestBcifEncoding::StringArray {
                kind: "StringArray",
                data_encoding: data_encoding.iter().map(TestBcifEncoding::from).collect(),
                string_data: string_data.clone(),
                offset_encoding: offset_encoding.iter().map(TestBcifEncoding::from).collect(),
                offsets: offsets.clone(),
            },
            _ => panic!("test fixtures only encode ByteArray and StringArray"),
        }
    }
}
