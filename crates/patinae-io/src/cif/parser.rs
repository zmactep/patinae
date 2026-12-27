//! mmCIF file parser
//!
//! Parses macromolecular CIF format files.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufReader, Read};

use lin_alg::f32::Vec3;
use patinae_mol::{Element, ObjectMolecule};

use crate::assembly::{AssemblyRow, AssemblyRows, CATEGORIES};
use crate::entity::{EntityCategory, EntityRows};
use crate::error::{IoError, IoResult};
use crate::logical_models::{
    build_molecules, ParsedAtom, ParsedLabels, ParsedModel, ParsedResidue,
};
use crate::traits::MoleculeReader;

use super::common::{
    apply_secondary_structure, parse_ss_record, SecondaryStructureRange, SsCategory,
};
use super::lexer::{Lexer, Token};

/// Pre-resolved column indices for _atom_site loop — avoids per-atom HashMap lookups
#[derive(Default)]
struct AtomSiteColumns {
    type_symbol: Option<usize>,
    label_atom_id: Option<usize>,
    auth_atom_id: Option<usize>,
    label_comp_id: Option<usize>,
    auth_comp_id: Option<usize>,
    label_asym_id: Option<usize>,
    auth_asym_id: Option<usize>,
    label_seq_id: Option<usize>,
    auth_seq_id: Option<usize>,
    label_entity_id: Option<usize>,
    pdbx_pdb_ins_code: Option<usize>,
    label_alt_id: Option<usize>,
    b_iso_or_equiv: Option<usize>,
    occupancy: Option<usize>,
    group_pdb: Option<usize>,
    pdbx_formal_charge: Option<usize>,
    id: Option<usize>,
    cartn_x: Option<usize>,
    cartn_y: Option<usize>,
    cartn_z: Option<usize>,
    pdbx_pdb_model_num: Option<usize>,
}

struct CifBlockData {
    name: String,
    title: String,
    models: BTreeMap<i32, ParsedModel>,
    cell: CellInfo,
    ss_ranges: Vec<SecondaryStructureRange>,
    space_group: Option<String>,
    assemblies: AssemblyRows,
    assembly_singles: BTreeMap<String, AssemblyRow>,
    assembly_error: Option<IoError>,
    entities: EntityRows,
}

impl CifBlockData {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            title: String::new(),
            models: BTreeMap::new(),
            cell: CellInfo::default(),
            ss_ranges: Vec::new(),
            space_group: None,
            assemblies: AssemblyRows::default(),
            assembly_singles: BTreeMap::new(),
            assembly_error: None,
            entities: EntityRows::default(),
        }
    }
}

#[derive(Clone, Copy)]
struct CellInfo {
    a: f32,
    b: f32,
    c: f32,
    alpha: f32,
    beta: f32,
    gamma: f32,
}

impl Default for CellInfo {
    fn default() -> Self {
        Self {
            a: 1.0,
            b: 1.0,
            c: 1.0,
            alpha: 90.0,
            beta: 90.0,
            gamma: 90.0,
        }
    }
}

impl CellInfo {
    fn has_non_default_lengths(&self) -> bool {
        (self.a - 1.0).abs() > 0.001 || (self.b - 1.0).abs() > 0.001 || (self.c - 1.0).abs() > 0.001
    }

    fn apply_to(self, mol: &mut ObjectMolecule, space_group: Option<&str>) {
        if self.has_non_default_lengths() {
            use patinae_mol::Symmetry;
            mol.symmetry = Some(Symmetry::new(
                space_group.unwrap_or("P 1"),
                [self.a, self.b, self.c],
                [self.alpha, self.beta, self.gamma],
            ));
        }
    }
}

impl AtomSiteColumns {
    /// Build column index struct from the loop column names
    fn from_columns(columns: &[&str]) -> Self {
        let mut cols = AtomSiteColumns::default();
        for (i, name) in columns.iter().enumerate() {
            match *name {
                "_atom_site.type_symbol" => cols.type_symbol = Some(i),
                "_atom_site.label_atom_id" => cols.label_atom_id = Some(i),
                "_atom_site.auth_atom_id" => cols.auth_atom_id = Some(i),
                "_atom_site.label_comp_id" => cols.label_comp_id = Some(i),
                "_atom_site.auth_comp_id" => cols.auth_comp_id = Some(i),
                "_atom_site.label_asym_id" => cols.label_asym_id = Some(i),
                "_atom_site.auth_asym_id" => cols.auth_asym_id = Some(i),
                "_atom_site.label_seq_id" => cols.label_seq_id = Some(i),
                "_atom_site.auth_seq_id" => cols.auth_seq_id = Some(i),
                "_atom_site.label_entity_id" => cols.label_entity_id = Some(i),
                "_atom_site.pdbx_PDB_ins_code" => cols.pdbx_pdb_ins_code = Some(i),
                "_atom_site.label_alt_id" => cols.label_alt_id = Some(i),
                "_atom_site.B_iso_or_equiv" => cols.b_iso_or_equiv = Some(i),
                "_atom_site.occupancy" => cols.occupancy = Some(i),
                "_atom_site.group_PDB" => cols.group_pdb = Some(i),
                "_atom_site.pdbx_formal_charge" => cols.pdbx_formal_charge = Some(i),
                "_atom_site.id" => cols.id = Some(i),
                "_atom_site.Cartn_x" => cols.cartn_x = Some(i),
                "_atom_site.Cartn_y" => cols.cartn_y = Some(i),
                "_atom_site.Cartn_z" => cols.cartn_z = Some(i),
                "_atom_site.pdbx_PDB_model_num" => cols.pdbx_pdb_model_num = Some(i),
                _ => {}
            }
        }
        cols
    }
}

/// mmCIF file reader
pub struct CifReader<R> {
    reader: BufReader<R>,
    bond_tolerance: f32,
}

impl<R: Read> CifReader<R> {
    /// Create a new CIF reader
    pub fn new(reader: R) -> Self {
        CifReader {
            reader: BufReader::new(reader),
            bond_tolerance: patinae_mol::DEFAULT_BOND_TOLERANCE,
        }
    }

    pub fn with_bond_tolerance(mut self, tolerance: f32) -> Self {
        self.bond_tolerance = tolerance;
        self
    }
}

impl<R: Read> MoleculeReader for CifReader<R> {
    fn read(&mut self) -> IoResult<ObjectMolecule> {
        self.read_all()?
            .into_iter()
            .next()
            .ok_or_else(IoError::empty_file)
    }

    fn read_all(&mut self) -> IoResult<Vec<ObjectMolecule>> {
        let mut content = String::new();
        self.reader
            .read_to_string(&mut content)
            .map_err(IoError::io)?;

        let mut lexer = Lexer::new(&content);
        let mut block = loop {
            match lexer.next() {
                Token::DataBlock(name) => break CifBlockData::new(name),
                Token::Eof => return Err(IoError::empty_file()),
                _ => {}
            }
        };

        let mut molecules = Vec::new();
        loop {
            match lexer.next() {
                Token::DataBlock(name) => {
                    molecules.extend(finish_block(block, self.bond_tolerance)?);
                    block = CifBlockData::new(name);
                }
                Token::Loop => parse_loop(&mut lexer, &mut block)?,
                Token::DataName(name) => parse_single(name, &mut lexer, &mut block),
                Token::Eof => break,
                _ => {}
            }
        }

        // All block data is owned. Release the text before building the last topology.
        drop(content);
        molecules.extend(finish_block(block, self.bond_tolerance)?);
        if molecules.is_empty() {
            Err(IoError::empty_file())
        } else {
            Ok(molecules)
        }
    }
}

fn finish_block(mut block: CifBlockData, bond_tolerance: f32) -> IoResult<Vec<ObjectMolecule>> {
    if block.models.is_empty() {
        return Ok(Vec::new());
    }

    // Resolve after reading the complete block: categories may follow the atoms.
    // Keep assembly errors deferred, including for blocks without atom data.
    if let Some(error) = block.assembly_error {
        return Err(error);
    }
    for (category, row) in block.assembly_singles {
        block.assemblies.push(&category, row);
    }
    let definitions = block.assemblies.resolve()?;
    let entities = block.entities.resolve()?;
    if definitions.is_empty() {
        for model in block.models.values_mut() {
            model.source_chains.clear();
        }
    }
    let models = block.models.into_values().collect();
    let mut molecules = build_molecules(&block.name, &block.title, models)?;

    for mol in &mut molecules {
        mol.assembly.definitions = definitions.clone();
        mol.entities = entities.clone();
        block.cell.apply_to(mol, block.space_group.as_deref());
        apply_secondary_structure(mol, &block.ss_ranges);

        // Classify atoms (protein, nucleic, solvent, etc.)
        // This is needed for cartoon representation to work
        mol.classify_atoms();

        // Generate covalent bonds from distances
        // CIF files typically don't include explicit bond information
        mol.generate_bonds(bond_tolerance);

        // Assign bond orders for known protein residues using atom name templates
        mol.assign_known_residue_bond_orders();
    }

    Ok(molecules)
}

fn ss_category(columns: &[&str]) -> Option<SsCategory> {
    [SsCategory::StructConf, SsCategory::StructSheetRange]
        .into_iter()
        .find(|category| {
            columns
                .iter()
                .any(|name| name.starts_with(category.prefix()))
        })
}

fn parse_loop(lexer: &mut Lexer<'_>, block: &mut CifBlockData) -> IoResult<()> {
    let mut columns = Vec::new();
    while let Token::DataName(name) = *lexer.peek() {
        columns.push(name);
        lexer.next();
    }
    let Some(first) = columns.first() else {
        return Ok(());
    };

    // Atom and SS columns can occur anywhere. Metadata is keyed by the first
    // column and can also be present in a mixed loop.
    let atoms = columns
        .iter()
        .any(|name| name.starts_with("_atom_site."))
        .then(|| AtomSiteColumns::from_columns(&columns));
    let ss = ss_category(&columns);
    let assembly = first
        .split_once('.')
        .map(|(category, _)| category)
        .filter(|category| CATEGORIES.contains(category));
    let entity = EntityCategory::of_data_name(first);
    if atoms.is_none() && ss.is_none() && assembly.is_none() && entity.is_none() {
        while lexer.next_value().is_some() {}
        return Ok(());
    }

    let mut fields = Vec::new();
    if assembly.is_some() || entity.is_some() {
        fields.extend(
            columns
                .iter()
                .map(|name| name.split_once('.').map(|(_, field)| field)),
        );
    }
    let ss_names: Vec<_> = ss.map_or_else(Vec::new, |category| {
        columns
            .iter()
            .map(|name| name.strip_prefix(category.prefix()))
            .collect()
    });
    let mut row = vec![None; columns.len()];
    let mut ss_fields = HashMap::new();
    let remaining = loop {
        let count = lexer.read_row(&mut row);
        if count != row.len() {
            break count;
        }

        if let Some(cols) = &atoms {
            parse_atom_site_row(cols, &row, &mut block.models)?;
        } else if let Some(category) = ss {
            ss_fields.clear();
            ss_fields.extend(
                ss_names
                    .iter()
                    .zip(&row)
                    .filter_map(|(&field, &value)| Some((field?, value?))),
            );
            if let Some(range) = parse_ss_record(category, &ss_fields) {
                block.ss_ranges.push(range);
            }
        }

        if let Some(category) = assembly {
            let mut record = AssemblyRow::new();
            for (&field, &value) in fields.iter().zip(&row) {
                if let (Some(field), Some(value)) = (field, value) {
                    record.insert(field.to_owned(), value.to_owned());
                }
            }
            block.assemblies.push(category, record);
        }
        if let Some(category) = entity {
            block.entities.push(category, |name| {
                let index = fields.iter().position(|&field| field == Some(name))?;
                row[index].map(str::to_owned)
            });
        }
    };

    // Atom and SS loops discard an incomplete final row.
    if remaining != 0 {
        if assembly.is_some() {
            block
                .assembly_error
                .get_or_insert_with(|| IoError::parse_msg("Incomplete assembly loop row"));
        }
        if entity.is_some() {
            block
                .entities
                .fail(IoError::parse_msg("Incomplete entity loop row"));
        }
    }
    Ok(())
}

fn parse_atom_site_row(
    cols: &AtomSiteColumns,
    row: &[Option<&str>],
    models: &mut BTreeMap<i32, ParsedModel>,
) -> IoResult<()> {
    // Helper: get column value by pre-resolved index
    macro_rules! col {
        ($idx:expr) => {
            $idx.and_then(|i| row[i])
        };
    }

    // Get element (prefer type_symbol over label_atom_id)
    let element_str = col!(cols.type_symbol)
        .or_else(|| col!(cols.label_atom_id))
        .unwrap_or("X");
    let element = Element::from_symbol(element_str).unwrap_or(Element::Unknown);

    // Get atom name (prefer auth_atom_id over label_atom_id)
    let atom_name = col!(cols.auth_atom_id)
        .or_else(|| col!(cols.label_atom_id))
        .unwrap_or("X");

    let resn_str = col!(cols.auth_comp_id)
        .or_else(|| col!(cols.label_comp_id))
        .unwrap_or("");

    let resv: i32 = col!(cols.auth_seq_id)
        .or_else(|| col!(cols.label_seq_id))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let chain_str = col!(cols.auth_asym_id)
        .or_else(|| col!(cols.label_asym_id))
        .unwrap_or("");

    let inscode = col!(cols.pdbx_pdb_ins_code)
        .and_then(|s| s.chars().next())
        .unwrap_or(' ');

    // mmCIF label residue ids, kept alongside the auth ids above
    let label_seq_id = col!(cols.label_seq_id)
        .and_then(|s| s.parse().ok())
        .filter(|&seq_id| seq_id > 0);

    let alt = col!(cols.label_alt_id)
        .and_then(|s| s.chars().next())
        .unwrap_or(' ');

    let b_factor = col!(cols.b_iso_or_equiv)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);

    let occupancy = col!(cols.occupancy)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1.0);

    let hetatm = col!(cols.group_pdb).map(|s| s == "HETATM").unwrap_or(false);

    let formal_charge = col!(cols.pdbx_formal_charge).and_then(|s| s.parse().ok());
    let serial = col!(cols.id).and_then(|s| s.parse().ok());

    // Coordinates
    let x: f32 = col!(cols.cartn_x)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let y: f32 = col!(cols.cartn_y)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let z: f32 = col!(cols.cartn_z)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);

    // Model number
    let model_num: i32 = col!(cols.pdbx_pdb_model_num)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);

    let model = models
        .entry(model_num)
        .or_insert_with(|| ParsedModel::new(model_num));
    model
        .source_chains
        .push(col!(cols.label_asym_id).unwrap_or(""));
    let labels = ParsedLabels::new(
        col!(cols.label_asym_id),
        col!(cols.label_entity_id),
        label_seq_id,
    );
    let chain = if chain_str.contains('-') {
        std::borrow::Cow::Owned(chain_str.replace('-', ""))
    } else {
        std::borrow::Cow::Borrowed(chain_str)
    };
    let residue = model.intern_residue(ParsedResidue {
        chain: &chain,
        resn: resn_str,
        resv,
        icode: inscode,
        segi: "",
        labels,
    })?;
    let name = model.intern_atom_name(atom_name)?;
    model.atoms.push(ParsedAtom {
        name,
        element,
        residue,
        alt,
        hetatm,
        serial,
        formal_charge,
        occupancy,
        b_factor,
    });
    model.coords.push(Vec3::new(x, y, z));
    Ok(())
}

/// Collect consecutive single items for one entity or secondary structure record.
fn single_fields<'a>(
    lexer: &mut Lexer<'a>,
    category: &str,
    mut field: &'a str,
) -> HashMap<&'a str, &'a str> {
    let mut fields = HashMap::new();
    loop {
        if let Some(Some(value)) = lexer.next_value() {
            fields.insert(field, value);
        }
        let Token::DataName(name) = *lexer.peek() else {
            break;
        };
        let Some((next, key)) = name.split_once('.') else {
            break;
        };
        if next != category {
            break;
        }
        lexer.next();
        field = key;
    }
    fields
}

fn parse_single<'a>(name: &'a str, lexer: &mut Lexer<'a>, block: &mut CifBlockData) {
    let Some((category, field)) = name.split_once('.') else {
        return;
    };

    if let Some(ss) = ss_category(&[name]) {
        let fields = single_fields(lexer, category, field);
        if let Some(range) = parse_ss_record(ss, &fields) {
            block.ss_ranges.push(range);
        }
    } else if let Some(entity) = EntityCategory::from_name(category) {
        let fields = single_fields(lexer, category, field);
        block
            .entities
            .push(entity, |key| fields.get(key).map(|s| (*s).to_owned()));
    } else if CATEGORIES.contains(&category) {
        if let Some(Some(value)) = lexer.next_value() {
            block
                .assembly_singles
                .entry(category.to_owned())
                .or_default()
                .insert(field.to_owned(), value.to_owned());
        }
    } else if matches!(category, "_cell" | "_symmetry" | "_entry") {
        // These scalar categories historically consume the next token even
        // when it is a field name or loop header, but never cross a block.
        let value = match lexer.next_value() {
            Some(Some(value)) => value,
            None if matches!(lexer.peek(), Token::DataName(_) | Token::Loop) => {
                lexer.next();
                return;
            }
            _ => return,
        };
        match category {
            "_cell" => match field {
                "length_a" => block.cell.a = value.parse().unwrap_or(1.0),
                "length_b" => block.cell.b = value.parse().unwrap_or(1.0),
                "length_c" => block.cell.c = value.parse().unwrap_or(1.0),
                "angle_alpha" => block.cell.alpha = value.parse().unwrap_or(90.0),
                "angle_beta" => block.cell.beta = value.parse().unwrap_or(90.0),
                "angle_gamma" => block.cell.gamma = value.parse().unwrap_or(90.0),
                _ => {}
            },
            "_symmetry" => {
                if field == "space_group_name_H-M"
                    || (field == "space_group_name_Hall" && block.space_group.is_none())
                {
                    let sg = value.trim();
                    if !sg.is_empty() && sg != "?" {
                        block.space_group = Some(sg.to_owned());
                    }
                }
            }
            "_entry" if block.title.is_empty() => block.title = value.to_owned(),
            _ => {}
        }
    }
}

#[cfg(test)]
const ONE_ATOM: &str = "loop_ _atom_site.id _atom_site.auth_asym_id _atom_site.auth_seq_id
_atom_site.label_asym_id _atom_site.label_entity_id
1 A 7 L 3";

#[test]
fn atom_loop_resumes_after_special_values_and_stops_before_metadata() {
    let cif = "data_test\nloop_ _atom_site.id _atom_site.label_atom_id _atom_site.Cartn_x\n\
               1 'C A' 1.5#comment\r\n2\t\"N #\" ?\r\n3\n;O 1\n;\n. 4 loop_extra 2.5\n\
               5 partial _entry.id after";
    let mol = CifReader::new(cif.as_bytes()).read().unwrap();
    assert_eq!(mol.title, "after");
    let atoms = mol.atoms_slice();
    assert_eq!(atoms.len(), 4);
    let coords = mol.get_coord_set(0).unwrap();
    for (i, (name, x)) in [
        ("C A", 1.5),
        ("N #", 0.0),
        ("O 1", 0.0),
        ("loop_extra", 2.5),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(atoms[i].name.as_ref(), name);
        assert_eq!(
            coords
                .get_atom_coord(patinae_mol::AtomIndex(i as u32))
                .unwrap()
                .x,
            x
        );
    }
}

#[test]
fn incomplete_loop_rows_leave_the_next_construct_intact() {
    for partial in [
        "loop_ _atom_site.id _atom_site.type_symbol 2",
        "loop_ _struct_conf.conf_type_id _struct_conf.beg_auth_asym_id
         _struct_conf.beg_auth_seq_id _struct_conf.end_auth_seq_id _struct_conf.id HELX_P A 7 7",
        "loop_ _struct_sheet_range.beg_auth_asym_id _struct_sheet_range.beg_auth_seq_id
         _struct_sheet_range.end_auth_seq_id _struct_sheet_range.id A 7 7",
        "loop_ _other.a _other.b 'data_not_a_block'",
    ] {
        for (tail, atoms, title, blocks) in [
            ("loop_ _atom_site.id 3", 2, "", 1),
            ("_entry.id after", 1, "after", 1),
            ("data_second loop_ _atom_site.id 4", 1, "", 2),
            ("", 1, "", 1),
        ] {
            let cif = format!("data_first\n{ONE_ATOM}\n{partial}\n{tail}");
            let mols = CifReader::new(cif.as_bytes()).read_all().unwrap();
            assert_eq!(mols.len(), blocks, "{cif}");
            assert_eq!(mols[0].atom_count(), atoms, "{cif}");
            assert_eq!(mols[0].title, title, "{cif}");
            assert_eq!(
                mols[0].atoms_slice()[0].ss_type,
                patinae_mol::SecondaryStructure::Loop,
                "{cif}"
            );
        }
    }
}

#[test]
fn incomplete_metadata_rows_fail_only_in_blocks_with_atoms() {
    for (partial, error) in [
        (
            "loop_ _pdbx_struct_assembly.id _pdbx_struct_assembly.details 1",
            "Incomplete assembly loop row",
        ),
        (
            "loop_ _entity.id _entity.type 1",
            "Incomplete entity loop row",
        ),
    ] {
        for tail in ["loop_ _other.value 1", "_entry.id after", "data_empty", ""] {
            let cif = format!("data_test\n{ONE_ATOM}\n{partial}\n{tail}");
            let err = CifReader::new(cif.as_bytes()).read().unwrap_err();
            assert_eq!(err.message(), Some(error), "{cif}");
        }
        let cif = format!("data_empty\n{partial}");
        assert!(CifReader::new(cif.as_bytes())
            .read_all()
            .unwrap_err()
            .is_empty_file());
        let cif = format!("{cif}\ndata_good\n{ONE_ATOM}\ndata_trailing\n{partial}");
        let mols = CifReader::new(cif.as_bytes()).read_all().unwrap();
        assert_eq!(mols.len(), 1);
        assert_eq!(mols[0].name, "good");

        let cif = format!("data_good\n{ONE_ATOM}\ndata_bad\n{partial}\n{ONE_ATOM}");
        let err = CifReader::new(cif.as_bytes()).read().unwrap_err();
        assert_eq!(err.message(), Some(error), "{cif}");
    }
}

#[test]
fn metadata_validation_is_deferred_and_assembly_errors_take_precedence() {
    let bad = "loop_ _entity.id ?\n_pdbx_struct_assembly.details invalid";
    let cif = format!("data_bad\n{bad}\ndata_good\n{ONE_ATOM}");
    assert_eq!(CifReader::new(cif.as_bytes()).read().unwrap().name, "good");

    for (fields, message) in [
        (bad, "Missing assembly field 'id'"),
        ("loop_ _entity.id ?", "Missing field '_entity.id'"),
    ] {
        let cif = format!("data_good\n{ONE_ATOM}\ndata_bad\n{fields}\n{ONE_ATOM}");
        let err = CifReader::new(cif.as_bytes()).read().unwrap_err();
        assert_eq!(err.message(), Some(message));
    }
}

#[test]
fn metadata_resolves_on_either_side_of_atoms_across_unknown_loops() {
    let metadata = "_cell.length_a 42
        _symmetry.space_group_name_Hall 'P 1'
        _symmetry.space_group_name_H-M ' P 2 '
        _entry.id ? _entry.name 'first title' _entry.id later
        _entity.id 3 _entity.type polymer
        loop_ _pdbx_struct_assembly.id _pdbx_struct_assembly.details
        1 'two chains'
        loop_ _struct_sheet_range.beg_auth_asym_id _struct_sheet_range.beg_auth_seq_id
        _struct_sheet_range.end_auth_seq_id A 7 7";
    let unknown = "loop_ _other.id _other.val 1 'loop_' 2\n;data_text\n;\n3 . 4 ?";
    for (before, after) in [(metadata, ONE_ATOM), (ONE_ATOM, metadata)] {
        let cif = format!("data_test\n{before}\n{unknown}\n{after}");
        let mol = CifReader::new(cif.as_bytes()).read().unwrap();
        assert_eq!(mol.title, "first title");
        let symmetry = mol.symmetry.as_ref().unwrap();
        assert_eq!(symmetry.cell_lengths, [42.0, 1.0, 1.0]);
        assert_eq!(symmetry.space_group, "P 2");
        assert_eq!(mol.entities[0].id, "3");
        assert_eq!(mol.assembly.definitions[0].details, "two chains");
        assert_eq!(mol.assembly.chains["L"], [0]);
        assert_eq!(
            mol.atoms_slice()[0].ss_type,
            patinae_mol::SecondaryStructure::Sheet
        );
    }
}

#[test]
fn missing_single_values_consume_structural_tokens_by_category() {
    for name in [
        "_entry.id",
        "_cell.length_a",
        "_symmetry.space_group_name_H-M",
    ] {
        let cif = format!("data_first\n{ONE_ATOM}\n{name} _entry.id lost\n{name} loop_ _atom_site.id 2\n{name}\ndata_next\n{ONE_ATOM}");
        let mols = CifReader::new(cif.as_bytes()).read_all().unwrap();
        assert_eq!(mols.len(), 2);
        assert_eq!(mols[0].title, "");
        assert_eq!(mols[0].atom_count(), 1);
    }
    let cif = format!(
        "data_test\n_struct_conf.id _entity.type _entity.id 3
        _pdbx_struct_assembly.details _pdbx_struct_assembly.id 1
        _struct_sheet_range.id\n{ONE_ATOM}"
    );
    let mol = CifReader::new(cif.as_bytes()).read().unwrap();
    assert_eq!(mol.entities[0].id, "3");
    assert_eq!(mol.assembly.definitions[0].id, "1");
}

#[test]
fn mixed_loop_headers_keep_both_atom_and_first_column_metadata() {
    let cif = "data_test
        loop_ _entity.id _atom_site.id _atom_site.label_asym_id
        3 10 L 4 11 ?
        loop_ _other.id _entity.id 1 5";
    let mol = CifReader::new(cif.as_bytes()).read().unwrap();
    assert_eq!(mol.entities.len(), 2);
    assert_eq!(mol.entities[1].id, "4");
    assert_eq!(mol.atoms_slice()[1].id, 11);
    assert_eq!(mol.atoms_slice()[1].residue.label_asym_id(), None);
}

#[test]
fn model_groups_preserve_block_order_and_sort_states_by_model_number() {
    let cif = format!("{ONE_ATOM}\ndata_empty\ndata_group
        loop_ _atom_site.id _atom_site.label_atom_id _atom_site.Cartn_x _atom_site.pdbx_PDB_model_num
        30 CA 3 3 20 N 2 2 10 CA 1 1
        data_last\n{ONE_ATOM}");
    let mols = CifReader::new(cif.as_bytes()).read_all().unwrap();
    assert_eq!(
        mols.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        ["group_model_1", "group_model_2", "last"]
    );
    assert_eq!(mols[0].state_count(), 2);
    assert_eq!(mols[0].atoms_slice()[0].id, 10);
    assert_eq!(
        mols[0]
            .get_coord_set(1)
            .unwrap()
            .get_atom_coord(patinae_mol::AtomIndex(0))
            .unwrap()
            .x,
        3.0
    );
    assert_eq!(
        CifReader::new(cif.as_bytes()).read().unwrap().name,
        "group_model_1"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use patinae_mol::SecondaryStructure;
    use std::sync::Arc;

    #[test]
    fn test_read_simple_cif() {
        let cif_data = r#"data_TEST
_entry.id TEST
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.label_asym_id
_atom_site.label_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
_atom_site.occupancy
_atom_site.B_iso_or_equiv
1 N N ALA A 1 0.000 0.000 0.000 1.00 20.00
2 C CA ALA A 1 1.458 0.000 0.000 1.00 20.00
3 C C ALA A 1 2.009 1.420 0.000 1.00 20.00
"#;

        let mut reader = CifReader::new(cif_data.as_bytes());
        let mol = reader.read().unwrap();

        assert_eq!(mol.name, "TEST");
        assert_eq!(mol.atom_count(), 3);
        assert_eq!(mol.state_count(), 1);
    }

    #[test]
    fn test_cif_loads_all_model_states() {
        let cif_data = r#"data_MODELS
_entry.id MODELS
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.label_asym_id
_atom_site.label_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
_atom_site.occupancy
_atom_site.B_iso_or_equiv
_atom_site.pdbx_PDB_model_num
1 C CA ALA A 1 0.000 0.000 0.000 1.00 20.00 1
2 O O  ALA A 1 1.000 0.000 0.000 1.00 20.00 1
3 C CA ALA A 1 0.500 0.000 0.000 1.00 20.00 2
4 O O  ALA A 1 1.500 0.000 0.000 1.00 20.00 2
"#;
        let mut reader = CifReader::new(cif_data.as_bytes());
        let mol = reader.read().unwrap();

        assert_eq!(mol.atom_count(), 2);
        assert_eq!(mol.state_count(), 2);

        let state_1 = mol
            .get_coord_set(0)
            .unwrap()
            .get_atom_coord(patinae_mol::AtomIndex(0));
        let state_2 = mol
            .get_coord_set(1)
            .unwrap()
            .get_atom_coord(patinae_mol::AtomIndex(0));
        assert_ne!(state_1, state_2);
    }

    #[test]
    fn test_parse_with_cell() {
        let cif_data = r#"data_1ABC
_cell.length_a 50.0
_cell.length_b 60.0
_cell.length_c 70.0
_cell.angle_alpha 90.0
_cell.angle_beta 90.0
_cell.angle_gamma 90.0
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
1 C 0.0 0.0 0.0
"#;

        let mut reader = CifReader::new(cif_data.as_bytes());
        let mol = reader.read().unwrap();

        assert!(mol.symmetry.is_some());
        let sym = mol.symmetry.as_ref().unwrap();
        assert!((sym.cell_lengths[0] - 50.0).abs() < 0.001);
    }

    #[test]
    fn test_parse_single_item_secondary_structure() {
        // Test single-item (non-loop) secondary structure format
        let cif_data = r#"data_TEST
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.auth_asym_id
_atom_site.auth_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
1 N N ALA A 1 0.0 0.0 0.0
2 C CA ALA A 1 1.5 0.0 0.0
3 N N GLU A 2 3.0 0.0 0.0
4 C CA GLU A 2 4.5 0.0 0.0
5 N N LEU A 3 6.0 0.0 0.0
6 C CA LEU A 3 7.5 0.0 0.0
#
_struct_conf.conf_type_id HELX_P
_struct_conf.id HELX_P1
_struct_conf.beg_auth_asym_id A
_struct_conf.beg_auth_seq_id 1
_struct_conf.end_auth_asym_id A
_struct_conf.end_auth_seq_id 3
"#;

        let mut reader = CifReader::new(cif_data.as_bytes());
        let mol = reader.read().unwrap();

        assert_eq!(mol.atom_count(), 6);

        // All atoms should have helix secondary structure
        for atom in mol.atoms() {
            assert_eq!(
                atom.ss_type,
                SecondaryStructure::Helix,
                "Atom {} resv={} should be Helix",
                atom.name,
                atom.residue.resv
            );
        }
    }

    #[test]
    fn test_parse_dna_nucleotides() {
        // Test that DNA nucleotides are parsed and classified correctly
        let cif_data = r#"data_TEST
loop_
_atom_site.group_PDB
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.auth_asym_id
_atom_site.auth_seq_id
_atom_site.auth_comp_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
ATOM 1  P P   DA I 1 DA 0.0 0.0 0.0
ATOM 2  C "C4'" DA I 1 DA 1.0 0.0 0.0
ATOM 3  P P   DT I 2 DT 2.0 0.0 0.0
ATOM 4  C "C4'" DT I 2 DT 3.0 0.0 0.0
ATOM 5  P P   DG I 3 DG 4.0 0.0 0.0
ATOM 6  C "C4'" DG I 3 DG 5.0 0.0 0.0
ATOM 7  P P   DC I 4 DC 6.0 0.0 0.0
ATOM 8  C "C4'" DC I 4 DC 7.0 0.0 0.0
"#;

        let mut reader = CifReader::new(cif_data.as_bytes());
        let mol = reader.read().unwrap();

        assert_eq!(mol.atom_count(), 8);

        // All atoms should be classified as nucleic
        use patinae_mol::AtomFlags;
        for atom in mol.atoms() {
            assert!(
                atom.state.flags.contains(AtomFlags::NUCLEIC),
                "Atom {} in residue {} should have NUCLEIC flag",
                atom.name,
                atom.residue.resn
            );
            assert!(
                atom.state.flags.contains(AtomFlags::POLYMER),
                "Atom {} in residue {} should have POLYMER flag",
                atom.name,
                atom.residue.resn
            );
        }

        // Check chain iteration: should have 1 chain (I) with 4 residues
        let chains: Vec<_> = mol.chains().collect();
        assert_eq!(chains.len(), 1, "Should have 1 chain");
        assert_eq!(chains[0].id(), "I");

        let residues: Vec<_> = chains[0].residues().collect();
        assert_eq!(residues.len(), 4, "Chain I should have 4 residues");
        assert_eq!(residues[0].resn(), "DA");
        assert_eq!(residues[1].resn(), "DT");
        assert_eq!(residues[2].resn(), "DG");
        assert_eq!(residues[3].resn(), "DC");

        // All should be classified as nucleic
        for r in &residues {
            assert!(r.is_nucleic(), "Residue {} should be nucleic", r.resn());
        }
    }

    #[test]
    fn test_parse_loop_secondary_structure() {
        // Test loop format secondary structure (existing behavior)
        let cif_data = r#"data_TEST
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.auth_asym_id
_atom_site.auth_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
1 N N ALA A 1 0.0 0.0 0.0
2 C CA ALA A 1 1.5 0.0 0.0
3 N N GLU A 2 3.0 0.0 0.0
4 C CA GLU A 2 4.5 0.0 0.0
#
loop_
_struct_conf.conf_type_id
_struct_conf.id
_struct_conf.beg_auth_asym_id
_struct_conf.beg_auth_seq_id
_struct_conf.end_auth_asym_id
_struct_conf.end_auth_seq_id
HELX_P HELX_P1 A 1 A 2
"#;

        let mut reader = CifReader::new(cif_data.as_bytes());
        let mol = reader.read().unwrap();

        assert_eq!(mol.atom_count(), 4);

        // All atoms should have helix secondary structure
        for atom in mol.atoms() {
            assert_eq!(
                atom.ss_type,
                SecondaryStructure::Helix,
                "Atom {} resv={} should be Helix",
                atom.name,
                atom.residue.resv
            );
        }
    }

    #[test]
    fn read_all_parses_multiple_data_blocks() {
        let cif_data = r#"data_FIRST
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.label_asym_id
_atom_site.label_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
1 C C LIG A 1 0.0 0.0 0.0
data_SECOND
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.label_asym_id
_atom_site.label_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
1 N N LIG B 1 1.0 0.0 0.0
"#;

        let mut reader = CifReader::new(cif_data.as_bytes());
        let molecules = reader.read_all().unwrap();

        assert_eq!(molecules.len(), 2);
        assert_eq!(molecules[0].name, "FIRST");
        assert_eq!(molecules[1].name, "SECOND");
    }

    #[test]
    fn read_all_groups_same_topology_models_as_states() {
        let cif_data = r#"data_TEST
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.label_asym_id
_atom_site.label_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
_atom_site.pdbx_PDB_model_num
1 N N ALA A 1 0.0 0.0 0.0 1
2 C CA ALA A 1 1.0 0.0 0.0 1
3 N N ALA A 1 0.5 0.0 0.0 2
4 C CA ALA A 1 1.5 0.0 0.0 2
"#;

        let mut reader = CifReader::new(cif_data.as_bytes());
        let molecules = reader.read_all().unwrap();

        assert_eq!(molecules.len(), 1);
        assert_eq!(molecules[0].atom_count(), 2);
        assert_eq!(molecules[0].state_count(), 2);
        assert_eq!(molecules[0].atoms_slice()[0].id, 1);
        assert_eq!(molecules[0].atoms_slice()[1].id, 2);
    }

    #[test]
    fn read_all_splits_incompatible_models() {
        let cif_data = r#"data_TEST
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.label_asym_id
_atom_site.label_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
_atom_site.pdbx_PDB_model_num
1 N N ALA A 1 0.0 0.0 0.0 1
2 C CA ALA A 1 1.0 0.0 0.0 1
1 N N GLY A 1 0.5 0.0 0.0 2
2 C CA GLY A 1 1.5 0.0 0.0 2
"#;

        let mut reader = CifReader::new(cif_data.as_bytes());
        let molecules = reader.read_all().unwrap();

        assert_eq!(molecules.len(), 2);
        assert_eq!(molecules[0].name, "TEST_model_1");
        assert_eq!(molecules[1].name, "TEST_model_2");
        assert_eq!(molecules[0].atoms_slice()[0].residue.resn, "ALA");
        assert_eq!(molecules[1].atoms_slice()[0].residue.resn, "GLY");
    }

    #[test]
    fn read_cif_str_returns_first_logical_molecule() {
        let cif_data = r#"data_TEST
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.label_asym_id
_atom_site.label_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
_atom_site.pdbx_PDB_model_num
1 N N ALA A 1 0.0 0.0 0.0 1
2 C CA ALA A 1 1.0 0.0 0.0 1
1 N N ALA B 1 0.5 0.0 0.0 2
"#;

        let molecule = crate::cif::read_cif_str(cif_data).unwrap();

        assert_eq!(molecule.atom_count(), 2);
        assert_eq!(molecule.state_count(), 1);
        assert_eq!(molecule.atoms_slice()[0].residue.chain, "A");
    }

    #[test]
    fn label_fields_are_kept_per_atom_when_they_differ_from_auth() {
        let cif_data = r#"data_AF3
loop_
_atom_site.group_PDB
_atom_site.id
_atom_site.type_symbol
_atom_site.label_atom_id
_atom_site.label_comp_id
_atom_site.label_asym_id
_atom_site.label_entity_id
_atom_site.label_seq_id
_atom_site.auth_atom_id
_atom_site.auth_comp_id
_atom_site.auth_asym_id
_atom_site.auth_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
ATOM 1 N N MSE B 2 1 N MET H 101 0.0 0.0 0.0
ATOM 2 SE SE MSE B 2 1 SE MET H 101 1.5 0.0 0.0
ATOM 3 N N GLY B 2 2 N GLY H 102 3.0 0.0 0.0
HETATM 4 O O HOH D 4 . O HOH H 201 6.0 0.0 0.0
"#;

        let mol = CifReader::new(cif_data.as_bytes()).read().unwrap();
        let atoms = mol.atoms_slice();

        let first = &atoms[0].residue;
        assert_eq!((first.chain.as_str(), first.resv), ("H", 101));
        assert_eq!(first.resn, "MET");
        assert_eq!(first.label_asym_id(), Some("B"));
        assert_eq!(first.label_entity_id(), Some("2"));
        assert_eq!(first.label_seq_id(), Some(1));
        assert!(Arc::ptr_eq(&atoms[0].residue, &atoms[1].residue));

        assert_eq!(atoms[2].residue.label_seq_id(), Some(2));
        assert!(!Arc::ptr_eq(&atoms[1].residue, &atoms[2].residue));

        let water = &atoms[3].residue;
        assert_eq!(water.label_asym_id(), Some("D"));
        assert_eq!(water.label_entity_id(), Some("4"));
        assert_eq!(water.label_seq_id(), None);
    }

    #[test]
    fn missing_label_columns_leave_label_fields_empty() {
        let cif_data = r#"data_AUTH
loop_
_atom_site.id
_atom_site.type_symbol
_atom_site.auth_atom_id
_atom_site.auth_comp_id
_atom_site.auth_asym_id
_atom_site.auth_seq_id
_atom_site.Cartn_x
_atom_site.Cartn_y
_atom_site.Cartn_z
1 N N ALA A 1 0.0 0.0 0.0
"#;

        let mol = CifReader::new(cif_data.as_bytes()).read().unwrap();
        let atom = &mol.atoms_slice()[0];

        assert_eq!(atom.residue.label_asym_id(), None);
        assert_eq!(atom.residue.label_entity_id(), None);
        assert_eq!(atom.residue.label_seq_id(), None);
    }
    #[test]
    fn source_labels_survive_normalization_missing_values_and_noncontiguous_rows() {
        let cif = "data_labels\nloop_\n_atom_site.id\n_atom_site.type_symbol\n_atom_site.auth_atom_id\n_atom_site.auth_comp_id\n_atom_site.auth_asym_id\n_atom_site.auth_seq_id\n_atom_site.label_asym_id\n_atom_site.label_entity_id\n_atom_site.label_seq_id\n_atom_site.Cartn_x\n_atom_site.Cartn_y\n_atom_site.Cartn_z\n1 C CA GLY A-1 7 L-01 001x 9 0 0 0\n2 C CA GLY A-1 7 ? . 10 5 0 0\n3 N N GLY A-1 7 L-01 001x 9 1 0 0\n";
        let mol = CifReader::new(cif.as_bytes()).read().unwrap();
        let atoms = mol.atoms_slice();
        assert_eq!(atoms[0].residue.chain, "A1");
        assert_eq!(atoms[0].residue.label_asym_id(), Some("L-01"));
        assert_eq!(atoms[0].residue.label_entity_id(), Some("001x"));
        assert_eq!(atoms[1].residue.label_asym_id(), None);
        assert_eq!(atoms[1].residue.label_entity_id(), None);
        assert_eq!(atoms[1].residue.label_seq_id(), Some(10));
        assert!(Arc::ptr_eq(&atoms[0].residue, &atoms[2].residue));
        assert!(!Arc::ptr_eq(&atoms[0].residue, &atoms[1].residue));
    }
}
