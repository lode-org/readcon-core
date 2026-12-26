//! Optional chemfiles -> readcon conversion (feature = "chemfiles").
//!
//! Maps a chemfiles [`Frame`](chemfiles::Frame) (and trajectory readers) into
//! a spec-v2 [`ConFrame`](crate::types::ConFrame) with geometry, optional
//! velocities, and frame/atom properties preserved in
//! [`FrameHeader::metadata`](crate::types::FrameHeader).
//!
//! Build with `cargo build --features chemfiles`. Default builds do not
//! require libchemfiles.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use chemfiles::{BondOrder, CellShape, Frame, Property, Trajectory, UnitCell};
use serde_json::{Value, json};

use super::{ChemfilesReadOpts, chemfiles_internal_units_json};
use crate::storage_dtype::FloatArray2;
use crate::types::{
    AtomDatum, Bond, ConFrame, ConFrameBuilder, FrameHeader, FrameMeta, PreboxHeader, meta,
};

// LLD 19 and later leave legacy .ctors uncalled.
// src/chemfiles_ctors.c runs those constructors from .init_array.
// This reference keeps that object in every link that uses chemfiles.
#[cfg(all(target_os = "linux", not(feature = "chemfiles-from-sources")))]
mod ctors {
    unsafe extern "C" {
        fn rc_chemfiles_run_ctors();
    }

    #[used]
    static RUN_CTORS: unsafe extern "C" fn() = rc_chemfiles_run_ctors;
}

/// Map chemfiles bond order to optional integer stored in CON `bonds` metadata.
fn bond_order_to_i32(order: BondOrder) -> Option<i32> {
    match order {
        BondOrder::Unknown => Some(0),
        BondOrder::Single => Some(1),
        BondOrder::Double => Some(2),
        BondOrder::Triple => Some(3),
        BondOrder::Quadruple => Some(4),
        BondOrder::Quintuplet => Some(5),
        BondOrder::Amide => Some(6),
        BondOrder::Aromatic => Some(7),
        _ => Some(0),
    }
}

/// Convert chemfiles topology bonds into readcon [`Bond`]s for `metadata["bonds"]`.
pub fn bonds_from_chemfiles_frame(frame: &Frame) -> Vec<Bond> {
    let topo = frame.topology();
    let pairs = topo.bonds();
    let orders = topo.bond_orders();
    let mut out = Vec::with_capacity(pairs.len());
    for (idx, pair) in pairs.iter().enumerate() {
        let i = pair[0] as u32;
        let j = pair[1] as u32;
        let order = orders.get(idx).and_then(|o| bond_order_to_i32(*o));
        let mut b = Bond::new(i, j);
        b.order = order;
        out.push(b);
    }
    out
}

/// Prefix for chemfiles frame properties that do not map to a reserved
/// `meta::*` key. Preserved under `chemfiles::<name>` so nothing is dropped.
pub const CHEMFILES_EXTRA_PREFIX: &str = "chemfiles::";

/// Prefix for per-atom property bags stored in frame metadata.
pub const CHEMFILES_ATOM_PROPS_KEY: &str = "chemfiles_atom_properties";

/// Chemfiles display names in **chemfiles / `atom_id` order** (not `atom_data` order).
///
/// CON only stores one symbol string per atom (element/type for the `.con` layout).
/// When chemfiles has a distinct display `name` (e.g. `H1`) vs atomic `type` (`H`),
/// the display name is preserved here so selection projection can restore
/// `name H1` without changing on-disk CON columns. Optional; absent for non-import frames.
pub const CHEMFILES_ATOM_NAMES_KEY: &str = "chemfiles_atom_names";

/// Chemfiles atomic types in **chemfiles / `atom_id` order** (parallel to names).
/// Used with [`CHEMFILES_ATOM_NAMES_KEY`] when projecting to chemfiles for selection.
pub const CHEMFILES_ATOM_TYPES_KEY: &str = "chemfiles_atom_types";

/// Residue list (`name`, optional `id`, remapped `atoms`) from chemfiles topology.
pub const CHEMFILES_RESIDUES_KEY: &str = "chemfiles_residues";

/// Provenance object for chemfiles internal units (length/velocity/angle/mass).
pub const CHEMFILES_UNIT_SYSTEM_KEY: &str = "chemfiles::unit_system";

/// Errors from chemfiles I/O or conversion.
#[derive(Debug)]
pub enum ChemfilesImportError {
    /// Wrapped chemfiles library error.
    Chemfiles(chemfiles::Error),
    /// Atom / property count mismatch or other structural problem.
    InvalidFrame(String),
    /// A NaN or infinite cell length or angle. The error names the field
    /// and, for a frame of a trajectory, its index.
    NonFiniteValue(crate::error::ParseError),
    /// I/O while reading a trajectory path.
    Io(std::io::Error),
    /// This build was compiled without the `chemfiles` Cargo feature.
    FeatureDisabled,
}

impl fmt::Display for ChemfilesImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChemfilesImportError::Chemfiles(e) => write!(f, "chemfiles error: {e}"),
            ChemfilesImportError::InvalidFrame(msg) => write!(f, "invalid chemfiles frame: {msg}"),
            ChemfilesImportError::NonFiniteValue(e) => write!(f, "invalid chemfiles frame: {e}"),
            ChemfilesImportError::Io(e) => write!(f, "I/O error: {e}"),
            ChemfilesImportError::FeatureDisabled => write!(
                f,
                "chemfiles support is not enabled in this build; rebuild with `--features chemfiles` (Python: `maturin develop --features python,chemfiles` or install the `chemfiles` extra from source — see docs)"
            ),
        }
    }
}

impl std::error::Error for ChemfilesImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ChemfilesImportError::Chemfiles(e) => Some(e),
            ChemfilesImportError::Io(e) => Some(e),
            ChemfilesImportError::NonFiniteValue(e) => Some(e),
            ChemfilesImportError::InvalidFrame(_) => None,
            ChemfilesImportError::FeatureDisabled => None,
        }
    }
}

impl From<chemfiles::Error> for ChemfilesImportError {
    fn from(e: chemfiles::Error) -> Self {
        ChemfilesImportError::Chemfiles(e)
    }
}

impl From<std::io::Error> for ChemfilesImportError {
    fn from(e: std::io::Error) -> Self {
        ChemfilesImportError::Io(e)
    }
}

/// Convert a chemfiles property into a JSON value for CON metadata extras.
pub fn property_to_json(prop: &Property) -> Value {
    match prop {
        Property::Bool(b) => Value::Bool(*b),
        Property::Double(d) => json!(d),
        Property::String(s) => Value::String(s.clone()),
        Property::Vector3D(v) => json!([v[0], v[1], v[2]]),
    }
}

fn normalize_meta_key(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

/// Map a chemfiles frame property name into a reserved `meta::*` key when possible.
///
/// Returns `None` when the property should be stored under `chemfiles::<name>`.
pub fn map_frame_property_key(name: &str) -> Option<&'static str> {
    match normalize_meta_key(name).as_str() {
        "energy" | "total_energy" | "e_pot" | "epot" | "potential_energy" => Some(meta::ENERGY),
        "time" | "simulation_time" => Some(meta::TIME),
        "timestep" | "dt" | "delta_t" => Some(meta::TIMESTEP),
        "frame_index" | "frame" | "index" => Some(meta::FRAME_INDEX),
        "fmax" | "max_force" | "maxforce" => Some(meta::FMAX),
        "convergence_fmax" => Some(meta::CONVERGENCE_FMAX),
        "convergence_energy" => Some(meta::CONVERGENCE_ENERGY),
        "generator" | "software" | "program" => Some(meta::GENERATOR),
        "converged" => Some(meta::CONVERGED),
        "neb_bead" | "bead" => Some(meta::NEB_BEAD),
        "neb_band" | "band" => Some(meta::NEB_BAND),
        _ => None,
    }
}

/// The value of a reserved key in the type the key has. `None` for a property
/// that holds anything else.
///
/// Every value of an extended XYZ comment line arrives as text, so numbers and
/// logicals are read from text too. A reserved number is finite, as the rules
/// of CON line 2 ask.
fn reserved_value(meta_key: &str, prop: &Property) -> Option<Value> {
    match (meta_key, prop) {
        (meta::GENERATOR, Property::String(text)) => Some(json!(text)),
        (meta::CONVERGED, Property::Bool(flag)) => Some(json!(flag)),
        (meta::CONVERGED, Property::String(text)) => {
            crate::extxyz_scan::logical(text.trim().as_bytes()).map(Value::Bool)
        }
        (meta::GENERATOR | meta::CONVERGED, _) => None,
        (meta::FRAME_INDEX | meta::NEB_BEAD | meta::NEB_BAND, Property::Double(number)) => {
            (number.is_finite() && *number >= 0.0 && number.fract() == 0.0)
                .then(|| json!(*number as u64))
        }
        (meta::FRAME_INDEX | meta::NEB_BEAD | meta::NEB_BAND, Property::String(text)) => {
            text.trim().parse::<u64>().ok().map(Value::from)
        }
        (_, Property::Double(number)) => number.is_finite().then(|| json!(number)),
        (_, Property::String(text)) => {
            let number = text.trim().parse::<f64>().ok()?;
            number.is_finite().then(|| json!(number))
        }
        (_, Property::Bool(_) | Property::Vector3D(_)) => None,
    }
}

/// Stores a property under its reserved key, or as an extra when it has none,
/// when its value does not fit the key, or when the key is taken.
fn insert_mapped_or_extra(
    metadata: &mut BTreeMap<String, Value>,
    chemfiles_name: &str,
    prop: &Property,
) {
    if let Some(meta_key) = map_frame_property_key(chemfiles_name)
        && !metadata.contains_key(meta_key)
        && let Some(value) = reserved_value(meta_key, prop)
    {
        metadata.insert(meta_key.into(), value);
    } else {
        metadata.insert(
            format!("{CHEMFILES_EXTRA_PREFIX}{chemfiles_name}"),
            property_to_json(prop),
        );
    }
}

fn cell_to_box_and_angles(cell: &UnitCell) -> ([f64; 3], [f64; 3]) {
    match cell.shape() {
        CellShape::Infinite => ([0.0, 0.0, 0.0], [90.0, 90.0, 90.0]),
        CellShape::Orthorhombic | CellShape::Triclinic => {
            let lengths = cell.lengths();
            let mut angles = cell.angles();
            // A triclinic cell has a NaN for the angles at a vector of length
            // zero. Those are 90, as `lengths_and_angles` has them.
            for (axis, angle) in angles.iter_mut().enumerate() {
                if lengths[(axis + 1) % 3] == 0.0 || lengths[(axis + 2) % 3] == 0.0 {
                    *angle = 90.0;
                }
            }
            (lengths, angles)
        }
    }
}

/// The axes that a `pbc` property calls periodic: one logical for all three
/// or one for each. `None` for any other value.
///
/// A chemfiles cell has no periodicity of its own. The property is the `pbc`
/// of an extended XYZ comment line, which arrives as text.
fn pbc_from_property(prop: &Property) -> Option<[bool; 3]> {
    let text = match prop {
        Property::Bool(all) => return Some([*all; 3]),
        Property::String(text) => text.trim(),
        Property::Double(_) | Property::Vector3D(_) => return None,
    };
    let list = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(text);
    let flags: Vec<bool> = list
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|token| !token.is_empty())
        .map(|token| crate::extxyz_scan::logical(token.as_bytes()))
        .collect::<Option<_>>()?;
    match flags[..] {
        [all] => Some([all; 3]),
        [a, b, c] => Some([a, b, c]),
        _ => None,
    }
}

fn stamp_chemfiles_units(metadata: &mut BTreeMap<String, Value>) {
    if !metadata.contains_key(meta::UNITS) {
        metadata.insert(meta::UNITS.into(), chemfiles_internal_units_json());
    }
    metadata.insert(
        CHEMFILES_UNIT_SYSTEM_KEY.into(),
        json!({
            "length": "angstrom",
            "velocity": "angstrom/ps",
            "angle": "degree",
            "mass": "amu",
        }),
    );
}

fn residues_from_chemfiles_frame(frame: &Frame) -> Vec<Value> {
    let topo = frame.topology();
    let n = topo.residues_count() as usize;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let Some(res) = topo.residue(i) else {
            continue;
        };
        let mut obj = serde_json::Map::new();
        obj.insert("name".into(), json!(res.name()));
        if let Some(id) = res.id() {
            obj.insert("id".into(), json!(id));
        }
        let atoms: Vec<Value> = res.atoms().into_iter().map(|a| json!(a)).collect();
        obj.insert("atoms".into(), Value::Array(atoms));
        let mut props = serde_json::Map::new();
        for (key, prop) in res.properties() {
            props.insert(key, property_to_json(&prop));
        }
        if !props.is_empty() {
            obj.insert("properties".into(), Value::Object(props));
        }
        out.push(Value::Object(obj));
    }
    out
}

fn remap_residue_atoms(residues: Vec<Value>, id_to_data: &BTreeMap<u64, u32>) -> Vec<Value> {
    let mut out = Vec::with_capacity(residues.len());
    for res in residues {
        let Some(obj) = res.as_object() else {
            continue;
        };
        let mut mapped = obj.clone();
        if let Some(atoms) = obj.get("atoms").and_then(|v| v.as_array()) {
            let remapped: Vec<Value> = atoms
                .iter()
                .filter_map(|v| v.as_u64())
                .filter_map(|chfl_idx| id_to_data.get(&chfl_idx).copied())
                .map(|i| json!(i))
                .collect();
            if remapped.is_empty() {
                continue;
            }
            mapped.insert("atoms".into(), Value::Array(remapped));
        }
        out.push(Value::Object(mapped));
    }
    out
}

fn apply_guess_bonds(frame: &mut Frame, guess_bonds: bool) -> Result<(), ChemfilesImportError> {
    if guess_bonds && frame.topology().bonds().is_empty() {
        frame.guess_bonds()?;
    }
    Ok(())
}

fn open_trajectory(
    path: &Path,
    opts: &ChemfilesReadOpts,
) -> Result<Trajectory, ChemfilesImportError> {
    let mut traj = match opts.format.as_deref() {
        Some(fmt) if !fmt.is_empty() => Trajectory::open_with_format(path, 'r', fmt)?,
        _ => Trajectory::open(path, 'r')?,
    };
    if let Some(topo) = opts.topology.as_ref() {
        match opts.topology_format.as_deref() {
            Some(fmt) if !fmt.is_empty() => {
                traj.set_topology_with_format(topo, fmt)?;
            }
            _ => {
                traj.set_topology_file(topo)?;
            }
        }
    }
    Ok(traj)
}

/// The cell vectors a, b and c, one per row (CON-cell.1).
///
/// `UnitCell::matrix` holds them as columns: its first row is
/// `a_x b_x c_x`.
fn lattice_vectors_json(cell: &UnitCell) -> Option<Value> {
    match cell.shape() {
        CellShape::Infinite => None,
        CellShape::Orthorhombic | CellShape::Triclinic => {
            let columns = cell.matrix();
            let rows: [[f64; 3]; 3] =
                std::array::from_fn(|vector| std::array::from_fn(|axis| columns[axis][vector]));
            Some(json!(rows))
        }
    }
}

/// Positions without `Frame::positions`.
///
/// Chemfiles 0.10 builds a slice from a null pointer when a corrupt file
/// produces a frame with no coordinate storage. That violates
/// `from_raw_parts` and aborts the process.
fn frame_positions(frame: &Frame) -> Result<&[[f64; 3]], ChemfilesImportError> {
    let n = frame.size();
    if n == 0 {
        return Ok(&[]);
    }
    let mut ptr = std::ptr::null_mut();
    let mut natoms = 0u64;
    let status = unsafe {
        chemfiles_sys::chfl_frame_positions(frame_c_handle(frame), &mut ptr, &mut natoms)
    };
    if status != chemfiles_sys::chfl_status::CHFL_SUCCESS || ptr.is_null() || natoms as usize != n {
        return Err(ChemfilesImportError::InvalidFrame(
            "chemfiles frame has no position storage".into(),
        ));
    }
    Ok(unsafe { std::slice::from_raw_parts(ptr, n) })
}

fn frame_velocities(frame: &Frame) -> Result<&[[f64; 3]], ChemfilesImportError> {
    let n = frame.size();
    if n == 0 || !frame.has_velocities() {
        return Err(ChemfilesImportError::InvalidFrame(
            "chemfiles frame has no velocities".into(),
        ));
    }
    let mut ptr = std::ptr::null_mut();
    let mut natoms = 0u64;
    let status = unsafe {
        chemfiles_sys::chfl_frame_velocities(frame_c_handle(frame), &mut ptr, &mut natoms)
    };
    if status != chemfiles_sys::chfl_status::CHFL_SUCCESS || ptr.is_null() || natoms as usize != n {
        return Err(ChemfilesImportError::InvalidFrame(
            "chemfiles frame has no velocity storage".into(),
        ));
    }
    Ok(unsafe { std::slice::from_raw_parts(ptr, n) })
}

/// Convert one chemfiles frame into a writer-ready [`ConFrame`].
///
/// Positions always come from the frame. A repeated symbol is one `Arc<str>`,
/// not a `String` per atom. Name and type sidecars are stored only when a
/// display name or atomic type differs from that CON symbol. Per-atom property
/// maps are built only for atoms that actually have properties.
///
/// - Velocities become the `velocities` section.
/// - A per-atom property `forces` or `force` that every atom has becomes the
///   `forces` section.
/// - The cell vectors become the rows of `lattice_vectors`. An axis is
///   periodic when its vector has a length and a frame property `pbc` does
///   not call it open.
/// - Frame properties map into reserved `meta::*` keys when names align and
///   the value has the type of the key; otherwise they are stored under
///   `chemfiles::<name>`.
/// - Other per-atom properties are collected under
///   `chemfiles_atom_properties`.
/// - Chemfiles topology bonds are stored under reserved `metadata["bonds"]`
///   (optional; absent when the chemfiles frame has no bonds).
/// - Residues land under [`CHEMFILES_RESIDUES_KEY`] (optional).
/// - Line-2 `units` is chemfiles internal (Å, ps, amu); see
///   [`chemfiles_internal_units_json`].
/// - `generator` defaults to `readcon-core chemfiles import` when unset.
/// - `frame_index` defaults to chemfiles `step` when unset.
///
/// # Errors
///
/// [`ChemfilesImportError::InvalidFrame`] when the cell holds a NaN or an
/// infinity, naming the field (`boxl[i]` or `angles[i]`), and for a
/// structural problem.
pub fn con_frame_from_chemfiles(frame: &Frame) -> Result<ConFrame, ChemfilesImportError> {
    con_frame_from_chemfiles_at(frame, None, None)
}

/// [`con_frame_from_chemfiles`] for frame `index` of a trajectory, which a
/// non-finite cell error names.
fn con_frame_from_chemfiles_at(
    frame: &Frame,
    index: Option<usize>,
    n_threads: Option<usize>,
) -> Result<ConFrame, ChemfilesImportError> {
    let n = frame.size();
    let positions = frame_positions(frame)?;
    if positions.len() != n {
        return Err(ChemfilesImportError::InvalidFrame(format!(
            "position count {} != atom count {n}",
            positions.len()
        )));
    }

    let cell_ref = frame.cell();
    let (boxl, angles) = cell_to_box_and_angles(&cell_ref);
    crate::types::check_cell_finite(&boxl, "boxl", &angles, "angles").map_err(|error| {
        let error = match index {
            Some(index) => error.in_frame(index as u64),
            None => error,
        };
        ChemfilesImportError::NonFiniteValue(error)
    })?;
    let velocities = if frame.has_velocities() {
        Some(frame_velocities(frame)?)
    } else {
        None
    };

    let geometry = import_geometry(frame, positions, velocities, n_threads)?;

    // An axis without a cell vector is open. A `pbc` property opens more of
    // them. It stays an extra when it calls an axis without a vector periodic.
    let has_vector = boxl.map(|length| length > 0.0);
    let mut pbc = has_vector;
    let mut metadata = BTreeMap::new();
    // chemfiles lists the properties in the order of a hash table. A reserved
    // key takes the property of its own name before one of another name.
    let mut properties: Vec<(String, Property)> = frame.properties().collect();
    properties.sort_by_cached_key(|(name, _)| {
        (
            map_frame_property_key(name) != Some(name.as_str()),
            name.clone(),
        )
    });
    for (key, prop) in properties {
        if normalize_meta_key(&key) == meta::PBC
            && let Some(named) = pbc_from_property(&prop)
        {
            pbc = std::array::from_fn(|axis| has_vector[axis] && named[axis]);
            if pbc == named {
                continue;
            }
        }
        insert_mapped_or_extra(&mut metadata, &key, &prop);
    }
    metadata.insert(meta::PBC.into(), json!(pbc));

    if !metadata.contains_key(meta::GENERATOR) {
        metadata.insert(
            meta::GENERATOR.into(),
            Value::String(format!(
                "readcon-core {} chemfiles {}",
                crate::VERSION,
                chemfiles::version()
            )),
        );
    }

    if !metadata.contains_key(meta::FRAME_INDEX) {
        metadata.insert(meta::FRAME_INDEX.into(), json!(frame.step() as u64));
    }

    if let Some(lv) = lattice_vectors_json(&cell_ref) {
        metadata.insert(meta::LATTICE_VECTORS.into(), lv);
    }

    if let Some(props) = geometry.atom_props {
        metadata.insert(CHEMFILES_ATOM_PROPS_KEY.into(), Value::Array(props));
    }
    if let Some((names, types)) = geometry.sidecars {
        metadata.insert(CHEMFILES_ATOM_NAMES_KEY.into(), Value::Array(names));
        metadata.insert(CHEMFILES_ATOM_TYPES_KEY.into(), Value::Array(types));
    }

    metadata.insert(
        format!("{CHEMFILES_EXTRA_PREFIX}library_version"),
        Value::String(chemfiles::version()),
    );
    stamp_chemfiles_units(&mut metadata);

    let mut sections = Vec::new();
    if geometry.velocities.is_some() {
        sections.push(crate::types::SECTION_VELOCITIES.into());
    }
    if geometry.forces.is_some() {
        sections.push(crate::types::SECTION_FORCES.into());
    }
    let sections_declared = !sections.is_empty();
    let header = FrameHeader {
        prebox_header: PreboxHeader::new(format!(
            "imported via chemfiles {}",
            chemfiles::version()
        )),
        boxl,
        angles,
        postbox_header: [String::new(), String::new()],
        natm_types: geometry.kinds.len(),
        natms_per_type: geometry.counts,
        masses_per_type: geometry.masses,
        spec_version: crate::CON_SPEC_VERSION,
        metadata: FrameMeta::from_map(metadata),
        sections,
        strict_validation: false,
        sections_declared,
        ids_from_file: false,
    };
    let mut con = crate::types::con_frame_coords_only_with_ids(
        header,
        geometry.atoms,
        geometry.positions,
        geometry.ids,
    );
    if let Some(column) = geometry.velocities {
        con.adopt_velocity_column(column);
    }
    if let Some(column) = geometry.forces {
        con.adopt_force_column(column);
    }

    let topo_empty = unsafe { rc_chemfiles_topology_empty(frame_c_handle(frame)) } != 0;
    let chfl_bonds = if topo_empty {
        Vec::new()
    } else {
        bonds_from_chemfiles_frame(frame)
    };
    if !chfl_bonds.is_empty() {
        let mut id_to_data_idx: BTreeMap<u64, u32> = BTreeMap::new();
        for (data_idx, atom) in con.atom_data.iter().enumerate() {
            id_to_data_idx.insert(atom.atom_id, data_idx as u32);
        }
        let mut remapped = Vec::with_capacity(chfl_bonds.len());
        for b in chfl_bonds {
            let Some(&i) = id_to_data_idx.get(&(b.i as u64)) else {
                continue;
            };
            let Some(&j) = id_to_data_idx.get(&(b.j as u64)) else {
                continue;
            };
            let mut bond = Bond::new(i, j);
            bond.order = b.order;
            remapped.push(bond);
        }
        if !remapped.is_empty() {
            con.header.set_bonds(&remapped);
        }
    }

    let chfl_residues = if topo_empty {
        Vec::new()
    } else {
        residues_from_chemfiles_frame(frame)
    };
    if !chfl_residues.is_empty() {
        let mut id_to_data_idx: BTreeMap<u64, u32> = BTreeMap::new();
        for (data_idx, atom) in con.atom_data.iter().enumerate() {
            id_to_data_idx.insert(atom.atom_id, data_idx as u32);
        }
        let remapped = remap_residue_atoms(chfl_residues, &id_to_data_idx);
        if !remapped.is_empty() {
            con.header
                .metadata
                .insert(CHEMFILES_RESIDUES_KEY.into(), Value::Array(remapped));
        }
    }

    Ok(con)
}

/// One symbol with one mass: a type of the CON header.
struct ImportedKind {
    symbol: Arc<str>,
    /// 0 until [`fill_missing_masses`] when chemfiles has no mass.
    mass: f64,
    /// An atom of this kind has the same name and type.
    canonical: bool,
}

struct ImportedGeometry {
    kinds: Vec<ImportedKind>,
    counts: Vec<usize>,
    masses: Vec<f64>,
    atoms: Vec<AtomDatum>,
    positions: FloatArray2,
    /// Row-major `(n, 3)` columns in the order of `atoms`.
    velocities: Option<Vec<f64>>,
    forces: Option<Vec<f64>>,
    ids: Vec<u64>,
    sidecars: Option<(Vec<Value>, Vec<Value>)>,
    atom_props: Option<Vec<Value>>,
}

/// `chemfiles::Frame` is one pointer to `CHFL_FRAME` in 0.10. The safe
/// `atom().name()` builds a fresh `String` on every call.
fn frame_c_handle(frame: &Frame) -> *mut chemfiles_sys::CHFL_FRAME {
    debug_assert_eq!(
        std::mem::size_of_val(frame),
        std::mem::size_of::<*mut chemfiles_sys::CHFL_FRAME>()
    );
    unsafe { std::mem::transmute_copy(frame) }
}

unsafe extern "C" {
    fn rc_chemfiles_classify_range(
        frame: *mut chemfiles_sys::CHFL_FRAME,
        begin: u64,
        end: u64,
        sym_of: *mut u32,
        names: *mut [u8; 16],
        masses: *mut f64,
        canonical: *mut u8,
        max_kinds: u32,
        n_kinds: *mut u32,
        any_extra: *mut u32,
        any_props: *mut u32,
    ) -> i32;
    fn rc_chemfiles_topology_empty(frame: *mut chemfiles_sys::CHFL_FRAME) -> i32;
    fn rc_chemfiles_matches(
        frame: *mut chemfiles_sys::CHFL_FRAME,
        begin: u64,
        end: u64,
        symbol: *const std::os::raw::c_char,
        mass: f64,
        bad: *mut u32,
    ) -> i32;
    fn rc_chemfiles_atom_view(
        frame: *mut chemfiles_sys::CHFL_FRAME,
        index: u64,
        name: *mut std::os::raw::c_char,
        name_cap: u64,
        type_name: *mut std::os::raw::c_char,
        type_cap: u64,
        mass: *mut f64,
        charge: *mut f64,
        nprops: *mut u64,
    ) -> i32;
}

fn c_view(
    frame: *mut chemfiles_sys::CHFL_FRAME,
    index: usize,
    name_buf: &mut Vec<u8>,
    type_buf: &mut Vec<u8>,
) -> Result<(usize, usize, f64, f64, u64), ChemfilesImportError> {
    loop {
        name_buf.fill(0);
        type_buf.fill(0);
        let mut mass = 0.0;
        let mut charge = 0.0;
        let mut nprops = 0u64;
        let status = unsafe {
            rc_chemfiles_atom_view(
                frame,
                index as u64,
                name_buf.as_mut_ptr().cast(),
                name_buf.len() as u64,
                type_buf.as_mut_ptr().cast(),
                type_buf.len() as u64,
                &mut mass,
                &mut charge,
                &mut nprops,
            )
        };
        if status != 0 {
            return Err(ChemfilesImportError::InvalidFrame(format!(
                "chemfiles atom {index} is missing"
            )));
        }
        let name_end = name_buf.iter().position(|&byte| byte == 0).unwrap_or(0);
        let type_end = type_buf.iter().position(|&byte| byte == 0).unwrap_or(0);
        let name_full = name_end + 1 < name_buf.len();
        let type_full = type_end + 1 < type_buf.len();
        if (name_full && type_full) || name_buf.len() >= 4096 {
            return Ok((name_end, type_end, mass, charge, nprops));
        }
        if !name_full {
            name_buf.resize(name_buf.len() * 2, 0);
        }
        if !type_full {
            type_buf.resize(type_buf.len() * 2, 0);
        }
    }
}

/// The CON symbol of a chemfiles atom: its type, or its name when the type is
/// missing or is only a number. LAMMPS files number the types of the force
/// field, and the element of such an atom is its name.
fn con_symbol<'a>(name: &'a [u8], atomic_type: &'a [u8]) -> &'a [u8] {
    if name.is_empty() {
        if atomic_type.is_empty() {
            return b"X";
        }
        return atomic_type;
    }
    if atomic_type.is_empty() || (is_type_number(atomic_type) && !is_type_number(name)) {
        return name;
    }
    atomic_type
}

fn is_type_number(text: &[u8]) -> bool {
    !text.is_empty() && text.iter().all(u8::is_ascii_digit)
}

fn intern_kind(kinds: &mut Vec<ImportedKind>, symbol: &[u8], mass: f64, canonical: bool) -> usize {
    let known = kinds.iter().position(|kind| {
        (kind.mass > 0.0) == (mass > 0.0)
            && !ConFrameBuilder::masses_differ(kind.mass, mass)
            && kind.symbol.as_bytes() == symbol
    });
    if let Some(index) = known {
        kinds[index].canonical |= canonical;
        return index;
    }
    let text = std::str::from_utf8(symbol).unwrap_or("X");
    kinds.push(ImportedKind {
        symbol: Arc::from(text),
        mass,
        canonical,
    });
    kinds.len() - 1
}

/// The mass chemfiles has for an element, or 1.0 when it knows none. A LAMMPS
/// dump without a mass column leaves the atoms without one.
fn standard_mass(symbol: &str) -> f64 {
    let mass = chemfiles::Atom::new(symbol).mass();
    if mass > 0.0 { mass } else { 1.0 }
}

/// Gives the atoms without a mass the mass of another atom of their symbol.
///
/// An atom whose name is its type comes first, because chemfiles took its
/// mass from the periodic table. With no mass for the symbol it is
/// [`standard_mass`]. The kinds keep the order in which their first atom occurs.
fn fill_missing_masses(kinds: &mut Vec<ImportedKind>, sym_of: &mut [u32]) {
    while let Some(empty) = kinds.iter().position(|kind| kind.mass == 0.0) {
        let same = |kind: &ImportedKind| kind.mass > 0.0 && kind.symbol == kinds[empty].symbol;
        let source = kinds
            .iter()
            .position(|kind| same(kind) && kind.canonical)
            .or_else(|| kinds.iter().position(same));
        let Some(source) = source else {
            kinds[empty].mass = standard_mass(&kinds[empty].symbol);
            continue;
        };
        let (kept, gone) = (empty.min(source), empty.max(source));
        kinds.swap(kept, source);
        kinds.remove(gone);
        for kind in sym_of.iter_mut() {
            let index = *kind as usize;
            if index == gone {
                *kind = kept as u32;
            } else if index > gone {
                *kind -= 1;
            }
        }
    }
}

#[cfg(test)]
std::thread_local! {
    static SCAN_SPAWNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Count a wide-scan worker on the calling thread. Tests read the count
/// back, because scoped workers have exited by the time the read returns.
#[inline(always)]
fn count_scan_spawn() {
    #[cfg(test)]
    SCAN_SPAWNS.with(|count| count.set(count.get() + 1));
}

fn parallel_uniform(
    handle: *mut chemfiles_sys::CHFL_FRAME,
    positions: &[[f64; 3]],
    n_threads: Option<usize>,
) -> Result<Option<ImportedGeometry>, ChemfilesImportError> {
    let n = positions.len();
    let mut name_buf = vec![0u8; 32];
    let mut type_buf = vec![0u8; 32];
    let (name_end, type_end, mass, charge, nprops) =
        c_view(handle, 0, &mut name_buf, &mut type_buf)?;
    if charge != 0.0 || nprops != 0 {
        return Ok(None);
    }
    let name = &name_buf[..name_end];
    let atomic_type = &type_buf[..type_end];
    if !atomic_type.is_empty() && name != atomic_type {
        return Ok(None);
    }
    let symbol_bytes = con_symbol(name, atomic_type);
    if symbol_bytes.len() >= 15 {
        return Ok(None);
    }
    let stored_mass = if mass > 0.0 {
        mass
    } else {
        standard_mass(std::str::from_utf8(symbol_bytes).unwrap_or("X"))
    };
    let mut symbol_c = vec![0u8; symbol_bytes.len() + 1];
    symbol_c[..symbol_bytes.len()].copy_from_slice(symbol_bytes);
    let threads = super::chemfiles_scan_threads(n_threads).min(n.max(1));
    let mut flags = vec![0u32; threads];
    let chunk = n.div_ceil(threads);
    let handle_bits = handle as usize;
    let symbol_bits = symbol_c.as_ptr() as usize;
    std::thread::scope(|scope| {
        for (thread, flag) in flags.iter_mut().enumerate() {
            let begin = thread * chunk;
            let end = (begin + chunk).min(n);
            if begin >= end {
                continue;
            }
            count_scan_spawn();
            scope.spawn(move || {
                let status = unsafe {
                    rc_chemfiles_matches(
                        handle_bits as *mut chemfiles_sys::CHFL_FRAME,
                        begin as u64,
                        end as u64,
                        symbol_bits as *const std::os::raw::c_char,
                        stored_mass,
                        flag,
                    )
                };
                if status != 0 {
                    *flag = 1;
                }
            });
        }
    });
    if flags.iter().any(|flag| *flag != 0) {
        return Ok(None);
    }
    let text = std::str::from_utf8(symbol_bytes).unwrap_or("X");
    let symbol: Arc<str> = Arc::from(text);
    let mut flat = Vec::with_capacity(n * 3);
    let src = unsafe { std::slice::from_raw_parts(positions.as_ptr().cast::<f64>(), n * 3) };
    flat.extend_from_slice(src);
    let xyz = flat.as_mut_ptr();
    crate::types::bump_arc_str(&symbol, n);
    let mut slots: Vec<std::mem::MaybeUninit<AtomDatum>> = Vec::with_capacity(n);
    // Every index is written before this buffer is read as `AtomDatum`.
    unsafe { slots.set_len(n) };
    let slot_bits = slots.as_mut_ptr() as usize;
    let xyz_bits = xyz as usize;
    let symbol_ref = &symbol;
    std::thread::scope(|scope| {
        for thread in 0..threads {
            let begin = thread * chunk;
            let end = (begin + chunk).min(n);
            if begin >= end {
                continue;
            }
            count_scan_spawn();
            scope.spawn(move || {
                let slot_ptr = slot_bits as *mut std::mem::MaybeUninit<AtomDatum>;
                let xyz = xyz_bits as *mut f64;
                for index in begin..end {
                    let arc = crate::types::share_arc_str(symbol_ref);
                    let coord = unsafe { xyz.add(index * 3) };
                    let x = unsafe { *coord };
                    let y = unsafe { *coord.add(1) };
                    let z = unsafe { *coord.add(2) };
                    unsafe {
                        (*slot_ptr.add(index)).write(AtomDatum::coords(
                            arc,
                            x,
                            y,
                            z,
                            [false, false, false],
                            index as u64,
                        ));
                    }
                }
            });
        }
    });
    let slot_ptr = slot_bits as *mut std::mem::MaybeUninit<AtomDatum>;
    let capacity = slots.capacity();
    let atoms = unsafe { Vec::from_raw_parts(slot_ptr.cast::<AtomDatum>(), n, capacity) };
    std::mem::forget(slots);
    crate::types::mark_uniform_symbol_drop(&atoms);
    let ids: Vec<u64> = (0..n as u64).collect();
    Ok(Some(ImportedGeometry {
        kinds: vec![ImportedKind {
            symbol,
            mass: stored_mass,
            canonical: true,
        }],
        counts: vec![n],
        masses: vec![stored_mass],
        atoms,
        positions: FloatArray2::from_f64_row_major(n, 3, flat),
        velocities: None,
        forces: None,
        ids,
        sidecars: None,
        atom_props: None,
    }))
}

struct RangeKinds {
    names: [[u8; 16]; 64],
    masses: [f64; 64],
    canonical: [u8; 64],
    n_kinds: u32,
    any_extra: u32,
    any_props: u32,
    status: i32,
    begin: usize,
    end: usize,
}

fn parallel_mixed(
    handle: *mut chemfiles_sys::CHFL_FRAME,
    positions: &[[f64; 3]],
    n_threads: Option<usize>,
) -> Result<Option<ImportedGeometry>, ChemfilesImportError> {
    let n = positions.len();
    let threads = super::chemfiles_scan_threads(n_threads).min(n.max(1));
    let chunk = n.div_ceil(threads);
    let mut sym_of = vec![0u32; n];
    let mut ranges = Vec::with_capacity(threads);
    for thread in 0..threads {
        let begin = thread * chunk;
        let end = (begin + chunk).min(n);
        ranges.push(RangeKinds {
            names: [[0; 16]; 64],
            masses: [0.0; 64],
            canonical: [0; 64],
            n_kinds: 0,
            any_extra: 0,
            any_props: 0,
            status: 0,
            begin,
            end,
        });
    }
    let sym_bits = sym_of.as_mut_ptr() as usize;
    let handle_bits = handle as usize;
    std::thread::scope(|scope| {
        for range in &mut ranges {
            if range.begin >= range.end {
                continue;
            }
            count_scan_spawn();
            scope.spawn(move || {
                let status = unsafe {
                    rc_chemfiles_classify_range(
                        handle_bits as *mut chemfiles_sys::CHFL_FRAME,
                        range.begin as u64,
                        range.end as u64,
                        (sym_bits as *mut u32).add(range.begin),
                        range.names.as_mut_ptr(),
                        range.masses.as_mut_ptr(),
                        range.canonical.as_mut_ptr(),
                        64,
                        &mut range.n_kinds,
                        &mut range.any_extra,
                        &mut range.any_props,
                    )
                };
                range.status = status;
            });
        }
    });
    if ranges
        .iter()
        .any(|range| range.status == 3 || range.any_extra != 0 || range.any_props != 0)
    {
        return Ok(None);
    }
    if ranges.iter().any(|range| range.status != 0) {
        return Err(ChemfilesImportError::InvalidFrame(
            "chemfiles frame scan failed".into(),
        ));
    }
    let mut kinds: Vec<ImportedKind> = Vec::new();
    for range in &ranges {
        let mut remap = [0u32; 64];
        for (local, slot) in remap[..range.n_kinds as usize].iter_mut().enumerate() {
            let end = range.names[local]
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(0);
            *slot = intern_kind(
                &mut kinds,
                &range.names[local][..end],
                range.masses[local],
                range.canonical[local] != 0,
            ) as u32;
        }
        for index in range.begin..range.end {
            sym_of[index] = remap[sym_of[index] as usize];
        }
    }
    if kinds.is_empty() {
        return Ok(None);
    }
    fill_missing_masses(&mut kinds, &mut sym_of);
    Ok(Some(grouped_geometry(
        kinds, &sym_of, positions, None, None,
    )))
}

/// Groups the atoms by kind, in the order the kinds first occur.
fn grouped_geometry(
    kinds: Vec<ImportedKind>,
    sym_of: &[u32],
    positions: &[[f64; 3]],
    velocities: Option<&[[f64; 3]]>,
    forces: Option<&[[f64; 3]]>,
) -> ImportedGeometry {
    let n = positions.len();
    let mut counts = vec![0usize; kinds.len()];
    for &kind in sym_of {
        counts[kind as usize] += 1;
    }
    let mut cursor = Vec::with_capacity(kinds.len());
    let mut start = 0usize;
    for &count in &counts {
        cursor.push(start);
        start += count;
    }
    let mut chem_at = vec![0usize; n];
    let mut next = cursor;
    for (index, &kind) in sym_of.iter().enumerate() {
        let slot = next[kind as usize];
        next[kind as usize] = slot + 1;
        chem_at[slot] = index;
    }
    let grouped = |rows: &[[f64; 3]]| {
        let mut flat = vec![0.0f64; n.saturating_mul(3)];
        for (row, &chem) in flat.chunks_exact_mut(3).zip(&chem_at) {
            row.copy_from_slice(&rows[chem]);
        }
        flat
    };
    let flat = grouped(positions);
    for (kind, &count) in kinds.iter().zip(&counts) {
        crate::types::bump_arc_str(&kind.symbol, count);
    }
    let mut atoms = Vec::with_capacity(n);
    let mut ids = Vec::with_capacity(n);
    for (row, &chem) in flat.chunks_exact(3).zip(&chem_at) {
        atoms.push(AtomDatum::coords(
            crate::types::share_arc_str(&kinds[sym_of[chem] as usize].symbol),
            row[0],
            row[1],
            row[2],
            [false, false, false],
            chem as u64,
        ));
        ids.push(chem as u64);
    }
    let masses = kinds.iter().map(|kind| kind.mass).collect();
    ImportedGeometry {
        kinds,
        counts,
        masses,
        atoms,
        positions: FloatArray2::from_f64_row_major(n, 3, flat),
        velocities: velocities.map(grouped),
        forces: forces.map(grouped),
        ids,
        sidecars: None,
        atom_props: None,
    }
}

fn scan_uniform(
    handle: *mut chemfiles_sys::CHFL_FRAME,
    positions: &[[f64; 3]],
    velocities: Option<&[[f64; 3]]>,
    n_threads: Option<usize>,
) -> Result<Option<ImportedGeometry>, ChemfilesImportError> {
    let n = positions.len();
    if n == 0 {
        return Ok(None);
    }
    // The allocation bound is measured on a few thousand atoms, on one thread.
    // A million-atom frame is checked in disjoint ranges.
    if velocities.is_none() && n >= 65_536 {
        if let Some(geometry) = parallel_uniform(handle, positions, n_threads)? {
            return Ok(Some(geometry));
        }
        if let Some(geometry) = parallel_mixed(handle, positions, n_threads)? {
            return Ok(Some(geometry));
        }
    }
    const MAX_KINDS: usize = 64;
    let mut sym_of = vec![0u32; n];
    let mut names = [[0u8; 16]; MAX_KINDS];
    let mut mass_of = [0.0f64; MAX_KINDS];
    let mut canonical = [0u8; MAX_KINDS];
    let mut n_kinds = 0u32;
    let mut any_extra = 0u32;
    let mut any_props = 0u32;
    let status = unsafe {
        rc_chemfiles_classify_range(
            handle,
            0,
            n as u64,
            sym_of.as_mut_ptr(),
            names.as_mut_ptr(),
            mass_of.as_mut_ptr(),
            canonical.as_mut_ptr(),
            MAX_KINDS as u32,
            &mut n_kinds,
            &mut any_extra,
            &mut any_props,
        )
    };
    if status == 3 || any_extra != 0 || any_props != 0 {
        return Ok(None);
    }
    if status != 0 {
        return Err(ChemfilesImportError::InvalidFrame(
            "chemfiles frame scan failed".into(),
        ));
    }
    let n_kinds = n_kinds as usize;
    let mut kinds = Vec::with_capacity(n_kinds);
    for index in 0..n_kinds {
        let end = names[index].iter().position(|&byte| byte == 0).unwrap_or(0);
        intern_kind(
            &mut kinds,
            &names[index][..end],
            mass_of[index],
            canonical[index] != 0,
        );
    }
    fill_missing_masses(&mut kinds, &mut sym_of);
    if kinds.len() == 1 && velocities.is_none() {
        let symbol = Arc::clone(&kinds[0].symbol);
        let mut flat = Vec::with_capacity(n * 3);
        let src = unsafe { std::slice::from_raw_parts(positions.as_ptr().cast::<f64>(), n * 3) };
        flat.extend_from_slice(src);
        let mut atoms = Vec::with_capacity(n);
        let mut ids = Vec::with_capacity(n);
        crate::types::bump_arc_str(&symbol, n);
        for grouped in 0..n {
            let base = grouped * 3;
            atoms.push(AtomDatum::coords(
                crate::types::share_arc_str(&symbol),
                flat[base],
                flat[base + 1],
                flat[base + 2],
                [false, false, false],
                grouped as u64,
            ));
            ids.push(grouped as u64);
        }
        crate::types::mark_uniform_symbol_drop(&atoms);
        let positions_soa = FloatArray2::from_f64_row_major(n, 3, flat);
        let masses = vec![kinds[0].mass];
        return Ok(Some(ImportedGeometry {
            kinds,
            counts: vec![n],
            masses,
            atoms,
            positions: positions_soa,
            velocities: None,
            forces: None,
            ids,
            sidecars: None,
            atom_props: None,
        }));
    }
    Ok(Some(grouped_geometry(
        kinds, &sym_of, positions, velocities, None,
    )))
}

/// Moves the forces out of the property bags of all atoms.
///
/// An extended XYZ file has them in a column `forces` (ASE) or `force` (QUIP).
/// A CON section holds a row for every atom, so forces of some atoms only, or
/// with a number that is not finite, stay in the bags.
fn take_forces(bags: &mut [BTreeMap<String, Value>]) -> Option<Vec<[f64; 3]>> {
    fn row(value: &Value) -> Option<[f64; 3]> {
        match value.as_array()?.as_slice() {
            [x, y, z] => Some([x.as_f64()?, y.as_f64()?, z.as_f64()?]),
            _ => None,
        }
    }
    if bags.is_empty() {
        return None;
    }
    let (name, rows) = ["forces", "force"].into_iter().find_map(|name| {
        let rows = bags.iter().map(|bag| row(bag.get(name)?));
        Some((name, rows.collect::<Option<Vec<_>>>()?))
    })?;
    for bag in bags {
        bag.remove(name);
    }
    Some(rows)
}

fn import_geometry(
    frame: &Frame,
    positions: &[[f64; 3]],
    velocities: Option<&[[f64; 3]]>,
    n_threads: Option<usize>,
) -> Result<ImportedGeometry, ChemfilesImportError> {
    let n = positions.len();
    let handle = frame_c_handle(frame);
    if let Some(geometry) = scan_uniform(handle, positions, velocities, n_threads)? {
        return Ok(geometry);
    }
    let mut kinds: Vec<ImportedKind> = Vec::new();
    let mut sym_of = Vec::with_capacity(n);
    let mut name_buf = vec![0u8; 32];
    let mut type_buf = vec![0u8; 32];
    let mut extras: Vec<(usize, String, String)> = Vec::new();
    let mut props: Vec<BTreeMap<String, Value>> = Vec::new();
    let mut any_props = false;

    for index in 0..n {
        let (name_end, type_end, mass, charge, prop_count) =
            c_view(handle, index, &mut name_buf, &mut type_buf)?;
        let name = &name_buf[..name_end];
        let atomic_type = &type_buf[..type_end];
        let symbol = con_symbol(name, atomic_type);
        let mass = if mass > 0.0 { mass } else { 0.0 };
        let kind = intern_kind(&mut kinds, symbol, mass, name == atomic_type);
        let display_differs = !name.is_empty() && name != symbol;
        let type_differs = !atomic_type.is_empty() && atomic_type != symbol;
        if display_differs || type_differs {
            let display = if name.is_empty() {
                std::str::from_utf8(symbol).unwrap_or("X").to_string()
            } else {
                std::str::from_utf8(name).unwrap_or("X").to_string()
            };
            let type_text = if atomic_type.is_empty() {
                std::str::from_utf8(symbol).unwrap_or("X").to_string()
            } else {
                std::str::from_utf8(atomic_type).unwrap_or("X").to_string()
            };
            extras.push((index, display, type_text));
        }
        if prop_count > 0 || charge != 0.0 {
            if !any_props {
                props.resize_with(index, BTreeMap::new);
                any_props = true;
            }
            let mut bag = BTreeMap::new();
            for (key, prop) in frame.atom(index).properties() {
                bag.insert(key, property_to_json(&prop));
            }
            if charge != 0.0 {
                bag.entry("charge".into()).or_insert_with(|| json!(charge));
            }
            props.push(bag);
        } else if any_props {
            props.push(BTreeMap::new());
        }
        sym_of.push(kind as u32);
    }

    fill_missing_masses(&mut kinds, &mut sym_of);
    let forces = take_forces(&mut props);
    let mut geometry = grouped_geometry(kinds, &sym_of, positions, velocities, forces.as_deref());

    if !extras.is_empty() {
        let mut names = Vec::with_capacity(n);
        let mut types = Vec::with_capacity(n);
        let mut extra_at = vec![None; n];
        for (index, display, atomic_type) in extras {
            extra_at[index] = Some((display, atomic_type));
        }
        for index in 0..n {
            let kind = &geometry.kinds[sym_of[index] as usize];
            let symbol = kind.symbol.as_ref().to_string();
            if let Some((display, atomic_type)) = extra_at[index].take() {
                names.push(Value::String(display));
                types.push(Value::String(atomic_type));
            } else {
                names.push(Value::String(symbol.clone()));
                types.push(Value::String(symbol));
            }
        }
        geometry.sidecars = Some((names, types));
    }
    if props.iter().any(|bag| !bag.is_empty()) {
        geometry.atom_props = Some(
            props
                .into_iter()
                .map(|bag| Value::Object(bag.into_iter().collect()))
                .collect(),
        );
    }
    Ok(geometry)
}

/// Open a trajectory with chemfiles and convert every step to [`ConFrame`].
pub fn con_frames_from_trajectory_path<P: AsRef<Path>>(
    path: P,
) -> Result<Vec<ConFrame>, ChemfilesImportError> {
    con_frames_from_trajectory_path_with(path, &ChemfilesReadOpts::default())
}

/// Open a trajectory with skip / stride / topology / `guess_bonds`.
///
/// Uses sequential [`Trajectory::read`] for the dense `start=0, step=1, stop=None`
/// path. Any other window uses [`Trajectory::read_step`]. The species scan
/// uses the machine worker count.
pub fn con_frames_from_trajectory_path_with<P: AsRef<Path>>(
    path: P,
    opts: &ChemfilesReadOpts,
) -> Result<Vec<ConFrame>, ChemfilesImportError> {
    con_frames_from_trajectory_path_with_threads(path, opts, None)
}

/// [`con_frames_from_trajectory_path_with`] with a worker count for the
/// species scan of a frame with at least 65536 atoms and no velocities.
/// Smaller frames scan on the calling thread.
///
/// `n_threads` of `None` or `Some(0)` uses `available_parallelism` clamped
/// to `1..=8`. `Some(1)` scans on one worker. `Some(n)` with `n >= 2`
/// uses `n` workers, at most 64 and never more workers than atoms.
pub fn con_frames_from_trajectory_path_with_threads<P: AsRef<Path>>(
    path: P,
    opts: &ChemfilesReadOpts,
    n_threads: Option<usize>,
) -> Result<Vec<ConFrame>, ChemfilesImportError> {
    let path = path.as_ref();
    let stride = opts.stride().map_err(ChemfilesImportError::InvalidFrame)?;
    let mut traj = open_trajectory(path, opts)?;
    let nsteps = traj.nsteps();
    let start = opts.start;
    let end = opts.stop.unwrap_or(nsteps).min(nsteps);
    if start > end {
        return Err(ChemfilesImportError::InvalidFrame(format!(
            "chemfiles start {start} is past stop {end} ({nsteps} steps)"
        )));
    }
    let mut frames = Vec::new();
    let mut chfl_frame = Frame::new();
    let dense = start == 0 && stride == 1 && opts.stop.is_none();
    if dense {
        for _ in 0..nsteps {
            traj.read(&mut chfl_frame)?;
            apply_guess_bonds(&mut chfl_frame, opts.guess_bonds)?;
            let index = frames.len();
            frames.push(con_frame_from_chemfiles_at(
                &chfl_frame,
                Some(index),
                n_threads,
            )?);
        }
    } else {
        let mut i = start;
        while i < end {
            traj.read_step(i, &mut chfl_frame)?;
            apply_guess_bonds(&mut chfl_frame, opts.guess_bonds)?;
            frames.push(con_frame_from_chemfiles_at(
                &chfl_frame,
                Some(i),
                n_threads,
            )?);
            i = i.saturating_add(stride);
        }
    }
    Ok(frames)
}

/// Read the first frame from a trajectory path.
pub fn con_frame_from_trajectory_path<P: AsRef<Path>>(
    path: P,
) -> Result<ConFrame, ChemfilesImportError> {
    con_frame_from_trajectory_path_nth(path, 0)
}

/// Read step `index` via chemfiles [`Trajectory::read_step`].
pub fn con_frame_from_trajectory_path_nth<P: AsRef<Path>>(
    path: P,
    index: usize,
) -> Result<ConFrame, ChemfilesImportError> {
    let path = path.as_ref();
    let mut traj = Trajectory::open(path, 'r')?;
    let nsteps = traj.nsteps();
    if index >= nsteps {
        return Err(ChemfilesImportError::InvalidFrame(format!(
            "frame {index} out of range ({nsteps} steps)"
        )));
    }
    let mut chfl_frame = Frame::new();
    traj.read_step(index, &mut chfl_frame)?;
    con_frame_from_chemfiles_at(&chfl_frame, Some(index), None)
}

/// Number of steps in a chemfiles trajectory ([`Trajectory::nsteps`]).
pub fn nsteps_from_trajectory_path<P: AsRef<Path>>(path: P) -> Result<usize, ChemfilesImportError> {
    let mut traj = Trajectory::open(path.as_ref(), 'r')?;
    Ok(traj.nsteps())
}

/// Read a trajectory from an in-memory buffer (chemfiles memory reader).
///
/// `format` is a chemfiles format string such as `"XYZ"` or `"PDB"`.
pub fn con_frames_from_memory(
    data: &str,
    format: &str,
) -> Result<Vec<ConFrame>, ChemfilesImportError> {
    con_frames_from_memory_with(data, format, &ChemfilesReadOpts::default())
}

/// In-memory read with skip / stride / `guess_bonds`.
pub fn con_frames_from_memory_with(
    data: &str,
    format: &str,
    opts: &ChemfilesReadOpts,
) -> Result<Vec<ConFrame>, ChemfilesImportError> {
    use chemfiles::MemoryTrajectoryReader;
    let stride = opts.stride().map_err(ChemfilesImportError::InvalidFrame)?;
    let mut reader = MemoryTrajectoryReader::new(data.as_bytes(), format)?;
    let nsteps = reader.nsteps();
    let start = opts.start;
    let end = opts.stop.unwrap_or(nsteps).min(nsteps);
    let mut frames = Vec::new();
    let mut chfl_frame = Frame::new();
    for i in 0..nsteps {
        reader.read(&mut chfl_frame)?;
        if i < start || i >= end || !(i - start).is_multiple_of(stride) {
            continue;
        }
        apply_guess_bonds(&mut chfl_frame, opts.guess_bonds)?;
        frames.push(con_frame_from_chemfiles_at(&chfl_frame, Some(i), None)?);
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chemfiles::{Atom, Frame, Property, UnitCell};
    use std::io::Write;

    #[test]
    fn build_script_recorded_a_known_string_abi() {
        let abi = env!("READCON_CHEMFILES_STRING_ABI");
        assert!(
            abi == "cow" || abi == "cxx11" || abi == "foreign",
            "linked chemfiles string ABI was {abi}"
        );
    }

    fn make_water_frame() -> Frame {
        let mut frame = Frame::new();
        frame.add_atom(&Atom::new("O"), [0.0, 0.0, 0.0], None);
        frame.add_atom(&Atom::new("H"), [0.96, 0.0, 0.0], None);
        frame.add_atom(&Atom::new("H"), [-0.24, 0.93, 0.0], None);
        frame.set_cell(&UnitCell::new([10.0, 10.0, 10.0]));
        frame.set_step(7);
        frame.set("energy", Property::Double(-12.5));
        frame.set("custom_note", Property::String("hello".into()));
        frame.set("time", Property::Double(1.25));
        frame
    }

    fn nan_length_error(frame_index: Option<usize>) -> String {
        match frame_index {
            Some(i) => format!("non-finite value: cell field boxl[0] of frame {i} is NaN"),
            None => "non-finite value: cell field boxl[0] is NaN".to_string(),
        }
    }

    fn assert_invalid_frame<T: std::fmt::Debug>(
        result: Result<T, ChemfilesImportError>,
        expected: &str,
    ) {
        match result {
            Err(ChemfilesImportError::NonFiniteValue(error)) => {
                assert!(error.is_non_finite_cell(), "{error:?}");
                assert_eq!(error.to_string(), expected);
            }
            other => panic!("expected NonFiniteValue({expected:?}), got {other:?}"),
        }
    }

    /// Write `finite` frames, then one frame whose first cell length is NaN.
    fn write_trajectory_with_nan_cell(path: &Path, format: &str, finite: usize) {
        let mut traj = Trajectory::open_with_format(path, 'w', format).expect("open for write");
        let mut frame = make_water_frame();
        for _ in 0..finite {
            traj.write(&frame).expect("write finite frame");
        }
        frame.set_cell(&UnitCell::new([f64::NAN, 10.0, 10.0]));
        traj.write(&frame).expect("write NaN-cell frame");
    }

    #[test]
    fn a_non_finite_cell_length_is_refused_with_its_field() {
        // A diagonal matrix is the one shape in which chemfiles holds a
        // non-finite length in every slot. It refuses -inf in the first.
        let cases = [
            (0, f64::NAN, "NaN"),
            (0, f64::INFINITY, "inf"),
            (1, f64::NAN, "NaN"),
            (1, f64::INFINITY, "inf"),
            (1, f64::NEG_INFINITY, "-inf"),
            (2, f64::NAN, "NaN"),
            (2, f64::INFINITY, "inf"),
            (2, f64::NEG_INFINITY, "-inf"),
        ];
        for (slot, value, token) in cases {
            let mut matrix = [[10.0, 0.0, 0.0], [0.0, 10.0, 0.0], [0.0, 0.0, 10.0]];
            matrix[slot][slot] = value;
            let mut frame = make_water_frame();
            frame.set_cell(&UnitCell::from_matrix(matrix));
            assert_invalid_frame(
                con_frame_from_chemfiles(&frame),
                &format!("non-finite value: cell field boxl[{slot}] is {token}"),
            );
        }
    }

    #[test]
    fn a_non_finite_angle_comes_with_a_non_finite_length_and_names_it() {
        // chemfiles refuses a non-finite angle and a non-triangular matrix,
        // so an angle is non-finite only when a length is. The length is the
        // first non-finite field.
        for (slot, value, token) in [(0, f64::NAN, "NaN"), (2, f64::INFINITY, "inf")] {
            let mut lengths = [10.0, 10.0, 10.0];
            lengths[slot] = value;
            let mut frame = make_water_frame();
            frame.set_cell(&UnitCell::triclinic(lengths, [80.0, 90.0, 100.0]));
            assert!(frame.cell().angles().iter().any(|angle| angle.is_nan()));
            assert_invalid_frame(
                con_frame_from_chemfiles(&frame),
                &format!("non-finite value: cell field boxl[{slot}] is {token}"),
            );
        }
    }

    #[test]
    fn a_finite_cell_still_converts_bit_for_bit() {
        let mut frame = make_water_frame();
        frame.set_cell(&UnitCell::triclinic(
            [10.123456789012345, 11.5, 12.25],
            [80.5, 95.25, 100.125],
        ));
        let con = con_frame_from_chemfiles(&frame).expect("finite cell");
        assert_eq!(con.header.boxl, frame.cell().lengths());
        assert_eq!(con.header.angles, frame.cell().angles());
    }

    #[test]
    fn a_trajectory_path_names_the_frame_with_the_non_finite_cell() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nan.trr");
        write_trajectory_with_nan_cell(&path, "TRR", 2);

        let dense = con_frames_from_trajectory_path_with(&path, &ChemfilesReadOpts::default());
        assert_invalid_frame(dense, &nan_length_error(Some(2)));

        let strided = con_frames_from_trajectory_path_with(
            &path,
            &ChemfilesReadOpts {
                start: 1,
                ..ChemfilesReadOpts::default()
            },
        );
        assert_invalid_frame(strided, &nan_length_error(Some(2)));

        assert_invalid_frame(
            con_frame_from_trajectory_path_nth(&path, 2),
            &nan_length_error(Some(2)),
        );
        assert!(con_frame_from_trajectory_path_nth(&path, 1).is_ok());

        let before_it = con_frames_from_trajectory_path_with(
            &path,
            &ChemfilesReadOpts {
                stop: Some(2),
                ..ChemfilesReadOpts::default()
            },
        )
        .expect("the finite frames before the bad one still read");
        assert_eq!(before_it.len(), 2);
    }

    #[test]
    fn an_in_memory_trajectory_names_the_frame_with_the_non_finite_cell() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nan.cif");
        write_trajectory_with_nan_cell(&path, "CIF", 1);
        let text = std::fs::read_to_string(&path).expect("cif text");
        assert_invalid_frame(
            con_frames_from_memory(&text, "CIF"),
            &nan_length_error(Some(1)),
        );
    }

    #[test]
    fn name_type_split_uses_one_mass_per_con_symbol() {
        let mut frame = Frame::new();
        let mut h1 = Atom::new("H1");
        h1.set_atomic_type("H");
        frame.add_atom(&h1, [0.0, 1.0, 2.0], None);
        frame.add_atom(&Atom::new("O"), [1.0, 2.0, 3.0], None);
        frame.add_atom(&Atom::new("O"), [2.0, 3.0, 4.0], None);
        frame.add_atom(&Atom::new("H"), [3.0, 4.0, 5.0], None);
        frame.set_cell(&UnitCell::new([10.0, 10.0, 10.0]));
        let con = con_frame_from_chemfiles(&frame).expect("H1 and H share CON type H");
        assert_eq!(con.header.natm_types, 2);
        assert_eq!(
            con.atom_data
                .iter()
                .filter(|a| a.symbol.as_ref() == "H")
                .count(),
            2
        );
        assert!(
            con.header
                .masses_per_type
                .iter()
                .any(|m| *m > 1.0 && *m < 2.0),
            "expected a hydrogen mass, got {:?}",
            con.header.masses_per_type
        );
    }

    #[test]
    fn a_type_number_gives_way_to_the_name() {
        assert_eq!(con_symbol(b"H", b"2"), b"H");
        assert_eq!(con_symbol(b"H1", b"H"), b"H");
        assert_eq!(con_symbol(b"", b"2"), b"2");
        assert_eq!(con_symbol(b"7", b"2"), b"2");
        assert_eq!(con_symbol(b"H", b""), b"H");
        assert_eq!(con_symbol(b"", b""), b"X");
        // The walk per atom and the threaded scan have the same rule. The
        // first atom has no number, so the scan meets one in the middle.
        let mut frame = Frame::new();
        for index in 0..65_536 {
            let mut atom = Atom::new("H");
            if index == 9 {
                atom.set_atomic_type("2");
            }
            frame.add_atom(&atom, [index as f64, 0.0, 0.0], None);
        }
        let con = con_frame_from_chemfiles(&frame).unwrap();
        assert_eq!(con.header.natms_per_type.len(), 1);
        assert_eq!(con.atom_data[9].symbol.as_ref(), "H");
        assert_eq!(con.header.metadata[CHEMFILES_ATOM_TYPES_KEY][9], "2");
    }

    /// HDO: chemfiles has two atoms H with their own masses.
    fn half_heavy_water(velocity: Option<[f64; 3]>, charge: f64) -> Frame {
        let mut frame = Frame::new();
        if velocity.is_some() {
            frame.add_velocities();
        }
        for (index, (name, mass)) in [("H", 1.008), ("O", 15.999), ("H", 2.014)]
            .into_iter()
            .enumerate()
        {
            let mut atom = Atom::new(name);
            atom.set_mass(mass);
            atom.set_charge(charge);
            frame.add_atom(&atom, [index as f64, 0.0, 0.0], velocity);
        }
        frame.set_cell(&UnitCell::new([10.0, 10.0, 10.0]));
        frame
    }

    #[test]
    fn isotopes_under_one_symbol_keep_their_masses() {
        // The scan, the scan with velocities, and the walk with properties.
        for (velocity, charge) in [(None, 0.0), (Some([0.1, 0.2, 0.3]), 0.0), (None, 0.5)] {
            let con = con_frame_from_chemfiles(&half_heavy_water(velocity, charge)).unwrap();
            assert_eq!(con.header.masses_per_type, [1.008, 15.999, 2.014]);
            assert_eq!(con.header.natms_per_type, [1, 1, 1]);
            let again = through_con_text(&con);
            assert_eq!(again.header.masses_per_type, [1.008, 15.999, 2.014]);
            let ids: Vec<u64> = again.atom_data.iter().map(|atom| atom.atom_id).collect();
            assert_eq!(ids, [0, 1, 2]);
        }
    }

    #[test]
    fn an_atom_without_a_mass_joins_its_symbol() {
        let kind = |mass, canonical| ImportedKind {
            symbol: Arc::from("H"),
            mass,
            canonical,
        };
        let resolve = |mut kinds: Vec<ImportedKind>, mut sym_of: Vec<u32>| {
            fill_missing_masses(&mut kinds, &mut sym_of);
            let masses: Vec<f64> = kinds.iter().map(|kind| kind.mass).collect();
            (masses, sym_of)
        };
        let split = vec![kind(0.0, true), kind(2.0, false), kind(1.008, true)];
        assert_eq!(
            resolve(split, vec![0, 1, 2]),
            (vec![1.008, 2.0], vec![0, 1, 0])
        );
        let first = vec![kind(3.0, false), kind(2.0, false), kind(0.0, true)];
        assert_eq!(
            resolve(first, vec![0, 1, 2]),
            (vec![3.0, 2.0], vec![0, 1, 0])
        );
        assert_eq!(
            resolve(vec![kind(0.0, true)], vec![0, 0]),
            (vec![1.008], vec![0, 0])
        );
        assert_eq!(
            resolve(vec![kind(1.0, false), kind(0.0, true)], vec![0, 1]),
            (vec![1.0], vec![0, 0])
        );
    }

    #[test]
    fn converts_geometry_and_mapped_metadata() {
        let frame = make_water_frame();
        let con = con_frame_from_chemfiles(&frame).expect("convert");
        assert_eq!(con.atom_data.len(), 3);
        assert_eq!(con.header.boxl, [10.0, 10.0, 10.0]);
        assert_eq!(con.header.angles, [90.0, 90.0, 90.0]);
        assert_eq!(con.header.natm_types, 2); // O and H grouped

        let symbols: Vec<&str> = con.atom_data.iter().map(|a| a.symbol.as_ref()).collect();
        assert!(symbols.contains(&"O"));
        assert!(symbols.contains(&"H"));

        assert_eq!(con.header.energy(), Some(-12.5));
        assert_eq!(con.header.time(), Some(1.25));
        assert_eq!(con.header.frame_index(), Some(7));

        let generator = con
            .header
            .metadata
            .get(meta::GENERATOR)
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert!(generator.contains("readcon-core"), "generator={generator}");
        assert!(generator.contains("chemfiles"), "generator={generator}");

        let extra = con
            .header
            .metadata
            .get(&format!("{CHEMFILES_EXTRA_PREFIX}custom_note"))
            .and_then(|v| v.as_str());
        assert_eq!(extra, Some("hello"));

        assert!(con.header.metadata.contains_key(meta::PBC));
        assert!(con.header.metadata.contains_key(meta::LATTICE_VECTORS));
        assert!(
            con.header
                .metadata
                .contains_key(&format!("{CHEMFILES_EXTRA_PREFIX}library_version"))
        );
    }

    #[test]
    fn a_star_count_line_does_not_abort() {
        let result = std::panic::catch_unwind(|| con_frames_from_memory("*\n\n", "XYZ"));
        let err = result
            .expect("chemfiles import panicked")
            .expect_err("not a frame");
        let message = err.to_string();
        assert!(
            message.contains("position")
                || message.contains("atoms")
                || message.contains("XYZ")
                || message.contains("chemfiles"),
            "{message}"
        );
    }

    #[test]
    fn copies_velocities_when_present() {
        let mut frame = Frame::new();
        frame.add_atom(&Atom::new("Cu"), [1.0, 2.0, 3.0], Some([0.1, 0.2, 0.3]));
        frame.add_velocities();
        {
            let vels = frame.velocities_mut().expect("vel buffer");
            vels[0] = [0.1, 0.2, 0.3];
        }
        frame.set_cell(&UnitCell::new([5.0, 5.0, 5.0]));

        let con = con_frame_from_chemfiles(&frame).expect("convert");
        assert!(con.has_velocities());
        let atom = &con.atom_data[0];
        let v = atom.velocity().expect("velocity on atom");
        assert!((v[0] - 0.1).abs() < 1e-12);
        assert!((v[1] - 0.2).abs() < 1e-12);
        assert!((v[2] - 0.3).abs() < 1e-12);
    }

    #[test]
    fn infinite_cell_sets_non_pbc_metadata() {
        let mut frame = Frame::new();
        frame.add_atom(&Atom::new("Ar"), [0.0, 0.0, 0.0], None);
        frame.set_cell(&UnitCell::infinite());
        let con = con_frame_from_chemfiles(&frame).expect("convert");
        let pbc = con.header.pbc().expect("pbc");
        assert_eq!(pbc, [false, false, false]);
        assert!(!con.header.metadata.contains_key(meta::LATTICE_VECTORS));
    }

    #[test]
    fn property_key_mapping_covers_aliases() {
        assert_eq!(map_frame_property_key("energy"), Some(meta::ENERGY));
        assert_eq!(map_frame_property_key("E_pot"), Some(meta::ENERGY));
        assert_eq!(map_frame_property_key("timestep"), Some(meta::TIMESTEP));
        assert_eq!(map_frame_property_key("dt"), Some(meta::TIMESTEP));
        assert_eq!(map_frame_property_key("weird_prop"), None);
    }

    #[test]
    fn imports_xyz_from_memory_via_chemfiles() {
        let xyz = "\
2
chemfiles xyz fixture
Cu 0.0 0.0 0.0
H  1.0 0.0 0.0
";
        let frames = con_frames_from_memory(xyz, "XYZ").expect("memory xyz");
        assert_eq!(frames.len(), 1);
        let con = &frames[0];
        assert_eq!(con.atom_data.len(), 2);
        let symbols: Vec<&str> = con.atom_data.iter().map(|a| a.symbol.as_ref()).collect();
        assert!(symbols.contains(&"Cu"));
        assert!(symbols.contains(&"H"));
        // XYZ via chemfiles typically has infinite/default cell
        assert!(con.header.metadata.contains_key(meta::GENERATOR));
    }

    #[test]
    fn imports_xyz_from_temp_file_via_chemfiles_io() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("water_fixture.xyz");
        {
            let mut f = std::fs::File::create(&path).expect("create xyz");
            write!(
                f,
                "\
3
water-like
O  0.000  0.000  0.000
H  0.957  0.000  0.000
H -0.240  0.927  0.000
"
            )
            .expect("write xyz");
        }

        let con = con_frame_from_trajectory_path(&path).expect("read xyz path");
        assert_eq!(con.atom_data.len(), 3);
        assert_eq!(con.header.natm_types, 2);
        let positions_ok = con.atom_data.iter().enumerate().any(|(index, a)| {
            a.symbol.as_ref() == "O" && con.xyz_at(index).iter().all(|value| value.abs() < 1e-6)
        });
        assert!(positions_ok, "expected O at origin in converted frame");
    }

    #[test]
    fn atom_properties_land_in_metadata_bag() {
        let mut frame = Frame::new();
        let mut atom = Atom::new("C");
        atom.set("partial_charge", Property::Double(-0.5));
        frame.add_atom(&atom, [0.0, 0.0, 0.0], None);
        frame.set_cell(&UnitCell::new([1.0, 1.0, 1.0]));

        let con = con_frame_from_chemfiles(&frame).expect("convert");
        let bag = con
            .header
            .metadata
            .get(CHEMFILES_ATOM_PROPS_KEY)
            .and_then(|v| v.as_array())
            .expect("atom props array");
        assert_eq!(bag.len(), 1);
        let q = bag[0]
            .get("partial_charge")
            .and_then(|v| v.as_f64())
            .expect("partial_charge");
        assert!((q - (-0.5)).abs() < 1e-12);
    }

    #[test]
    fn stamps_chemfiles_internal_units_not_con_default_fs() {
        let frame = make_water_frame();
        let con = con_frame_from_chemfiles(&frame).expect("convert");
        assert_eq!(con.header.length_unit(), Some("angstrom"));
        assert_eq!(con.header.unit_for("time"), Some("ps"));
        assert_eq!(con.header.unit_for("mass"), Some("amu"));
        assert_eq!(con.header.energy_unit(), Some("eV"));
        let sys = con
            .header
            .metadata
            .get(CHEMFILES_UNIT_SYSTEM_KEY)
            .and_then(|v| v.as_object())
            .expect("unit_system");
        assert_eq!(
            sys.get("velocity").and_then(|v| v.as_str()),
            Some("angstrom/ps")
        );
        assert_eq!(sys.get("angle").and_then(|v| v.as_str()), Some("degree"));
    }

    #[test]
    fn gro_nm_converts_to_angstrom_via_chemfiles() {
        // GROMACS .gro is nm; chemfiles converts lengths to Å.
        let gro = "\
water
    2
    1WATER  OW     1   0.000   0.000   0.000
    1WATER  HW     2   0.100   0.000   0.000
   1.00000   1.00000   1.00000
";
        let frames = con_frames_from_memory(gro, "GRO").expect("gro");
        assert_eq!(frames.len(), 1);
        let con = &frames[0];
        assert_eq!(con.header.length_unit(), Some("angstrom"));
        assert!(
            (con.header.boxl[0] - 10.0).abs() < 1e-6,
            "box={:?}",
            con.header.boxl
        );
        let hw = con
            .atom_data
            .iter()
            .position(|a| a.symbol.as_ref() == "H" || a.symbol.as_ref() == "HW")
            .expect("H");
        // 0.100 nm → 1.00 Å
        assert!(
            (con.x_at(hw) - 1.0).abs() < 1e-6,
            "H.x()={} (expected 1 Å)",
            con.x_at(hw)
        );
        let residues = con
            .header
            .metadata
            .get(CHEMFILES_RESIDUES_KEY)
            .and_then(|v| v.as_array())
            .expect("residues");
        assert!(!residues.is_empty());
        assert_eq!(
            residues[0].get("name").and_then(|v| v.as_str()),
            Some("WATER")
        );
    }

    #[test]
    fn read_step_nth_and_stride() {
        let xyz = "\
2
frame0
Cu 0.0 0.0 0.0
H  1.0 0.0 0.0
2
frame1
Cu 2.0 0.0 0.0
H  3.0 0.0 0.0
2
frame2
Cu 4.0 0.0 0.0
H  5.0 0.0 0.0
";
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("three.xyz");
        std::fs::write(&path, xyz).expect("write");

        assert_eq!(nsteps_from_trajectory_path(&path).expect("nsteps"), 3);
        let mid = con_frame_from_trajectory_path_nth(&path, 1).expect("nth 1");
        let cu = mid
            .atom_data
            .iter()
            .position(|a| a.symbol.as_ref() == "Cu")
            .expect("Cu");
        assert!((mid.x_at(cu) - 2.0).abs() < 1e-12);

        let opts = ChemfilesReadOpts {
            start: 0,
            step: 2,
            stop: None,
            ..ChemfilesReadOpts::default()
        };
        let strided = con_frames_from_trajectory_path_with(&path, &opts).expect("stride");
        assert_eq!(strided.len(), 2); // frames 0 and 2
        let cu0 = strided[0]
            .atom_data
            .iter()
            .position(|a| a.symbol.as_ref() == "Cu")
            .unwrap();
        let cu2 = strided[1]
            .atom_data
            .iter()
            .position(|a| a.symbol.as_ref() == "Cu")
            .unwrap();
        assert!((strided[0].x_at(cu0) - 0.0).abs() < 1e-12);
        assert!((strided[1].x_at(cu2) - 4.0).abs() < 1e-12);

        let err = con_frame_from_trajectory_path_nth(&path, 99).unwrap_err();
        assert!(err.to_string().contains("out of range"), "{err}");
    }

    #[test]
    fn an_explicit_one_thread_matches_the_default_read() {
        let xyz = "\
3
water
O  0.000  0.000  0.000
H  0.957  0.000  0.000
H -0.240  0.927  0.000
";
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("water.xyz");
        std::fs::write(&path, xyz).expect("write");
        let auto = con_frames_from_trajectory_path(&path).expect("default");
        let serial = con_frames_from_trajectory_path_with_threads(
            &path,
            &ChemfilesReadOpts::default(),
            Some(1),
        )
        .expect("one thread");
        assert_eq!(serial.len(), auto.len());
        let left = &serial[0];
        let right = &auto[0];
        assert_eq!(left.atom_data.len(), right.atom_data.len());
        for index in 0..left.atom_data.len() {
            assert_eq!(left.atom_data[index].symbol, right.atom_data[index].symbol);
            assert_eq!(left.x_at(index), right.x_at(index));
            assert_eq!(left.y_at(index), right.y_at(index));
            assert_eq!(left.z_at(index), right.z_at(index));
        }
    }

    /// An XYZ frame of `n` atoms cycling through `symbols`.
    fn write_wide_xyz(path: &Path, n: usize, symbols: &[&str]) {
        use std::fmt::Write as _;
        let mut text = String::with_capacity(n * 40);
        writeln!(text, "{n}\nwide").unwrap();
        for index in 0..n {
            let symbol = symbols[index % symbols.len()];
            let x = (index % 97) as f64 * 0.25;
            let y = (index % 89) as f64 * 0.5;
            let z = index as f64 * 0.001;
            writeln!(text, "{symbol} {x:.4} {y:.4} {z:.4}").unwrap();
        }
        std::fs::write(path, text).expect("write");
    }

    /// Read `path` with `n_threads`, returning the CON bytes and the scan
    /// workers the read started on this thread.
    fn read_counting_spawns(path: &Path, n_threads: Option<usize>) -> (Vec<u8>, usize) {
        read_window_counting_spawns(path, &ChemfilesReadOpts::default(), n_threads)
    }

    fn read_window_counting_spawns(
        path: &Path,
        opts: &ChemfilesReadOpts,
        n_threads: Option<usize>,
    ) -> (Vec<u8>, usize) {
        SCAN_SPAWNS.with(|count| count.set(0));
        let frames =
            con_frames_from_trajectory_path_with_threads(path, opts, n_threads).expect("read");
        let spawns = SCAN_SPAWNS.with(|count| count.replace(0));
        let bytes = crate::writer::write_frames_to_vec(&frames).expect("con bytes");
        (bytes, spawns)
    }

    fn default_scan_threads() -> usize {
        std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1)
            .clamp(1, 8)
    }

    /// One species takes `parallel_uniform`, which spawns once per worker for
    /// the check and once per worker for the fill.
    #[test]
    fn a_wide_uniform_read_starts_the_requested_scan_workers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wide_ar.xyz");
        write_wide_xyz(&path, 65_536, &["Ar"]);
        let (reference, spawns) = read_counting_spawns(&path, Some(1));
        assert_eq!(spawns, 2, "Some(1)");
        for (request, workers) in [
            (Some(3), 3),
            (Some(7), 7),
            (Some(1000), 64),
            (Some(0), default_scan_threads()),
            (None, default_scan_threads()),
        ] {
            let (bytes, spawns) = read_counting_spawns(&path, request);
            assert_eq!(spawns, 2 * workers, "{request:?}");
            assert!(bytes == reference, "{request:?} changed the CON bytes");
        }
        // A bounded window reads through `read_step` instead of `read`.
        let window = ChemfilesReadOpts {
            stop: Some(1),
            ..ChemfilesReadOpts::default()
        };
        let (bytes, spawns) = read_window_counting_spawns(&path, &window, Some(3));
        assert_eq!(spawns, 6, "windowed Some(3)");
        assert!(
            bytes == reference,
            "the windowed read changed the CON bytes"
        );
    }

    /// Several species fail the uniform check on every worker, then classify
    /// on `parallel_mixed` with the same worker count.
    #[test]
    fn a_wide_mixed_read_starts_the_requested_scan_workers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wide_water.xyz");
        write_wide_xyz(&path, 65_537, &["O", "H", "H", "Na", "Cl"]);
        let (reference, spawns) = read_counting_spawns(&path, Some(1));
        assert_eq!(spawns, 2, "Some(1)");
        for (request, workers) in [
            (Some(3), 3),
            (Some(8), 8),
            (Some(1000), 64),
            (None, default_scan_threads()),
        ] {
            let (bytes, spawns) = read_counting_spawns(&path, request);
            assert_eq!(spawns, 2 * workers, "{request:?}");
            assert!(bytes == reference, "{request:?} changed the CON bytes");
        }
        let text = String::from_utf8(reference).expect("utf8");
        let frames = crate::iterators::frames_from_text(&text, None).expect("parse");
        assert_eq!(frames[0].atom_data.len(), 65_537);
    }

    /// Water in which the first and the last H have a mass of their own. The
    /// others have none, except the middle one with `typed_middle`.
    fn water_with_masses(n: usize, typed_middle: bool) -> Frame {
        let middle_h = (n / 2) | 1;
        let last_h = if n.is_multiple_of(2) { n - 1 } else { n - 2 };
        let mut frame = Frame::new();
        for index in 0..n {
            let hydrogen = index % 2 == 1;
            let mut atom = Atom::new(if hydrogen { "H" } else { "O" });
            if hydrogen && !(typed_middle && index == middle_h) {
                atom.set_atomic_type("");
                atom.set_mass(0.0);
            }
            if index == 1 {
                atom.set_mass(2.0);
            }
            if index == last_h {
                atom.set_mass(3.0);
            }
            frame.add_atom(&atom, [index as f64 * 0.001, 0.0, 0.0], None);
        }
        frame.set_cell(&UnitCell::new([100.0, 100.0, 100.0]));
        frame
    }

    /// The wide scan splits the kinds as the serial scan at every count.
    #[test]
    fn a_wide_mixed_read_keeps_every_mass_at_every_count() {
        for typed_middle in [false, true] {
            let narrow = water_with_masses(65_535, typed_middle);
            let serial = con_frame_from_chemfiles_at(&narrow, None, None).unwrap();
            let expected = serial.header.masses_per_type.clone();
            // An H without a mass takes the periodic table's, or the first.
            let hydrogens: &[f64] = if typed_middle {
                &[2.0, 1.008, 3.0]
            } else {
                &[2.0, 3.0]
            };
            assert_eq!(expected[1..], *hydrogens);
            let counts = &serial.header.natms_per_type;
            assert_eq!(counts[counts.len() - 1], 1);
            assert_eq!(counts[1] == 1, typed_middle);
            let wide = water_with_masses(65_537, typed_middle);
            for request in [Some(1), Some(2), Some(3), Some(8), None] {
                let frame = con_frame_from_chemfiles_at(&wide, None, request).unwrap();
                assert_eq!(
                    frame.header.masses_per_type, expected,
                    "typed_middle={typed_middle} {request:?}"
                );
                assert_eq!(frame.header.natms_per_type[1] == 1, typed_middle);
            }
        }
    }

    /// Below 65536 atoms the scan stays on the calling thread at any count.
    #[test]
    fn a_frame_below_the_wide_threshold_starts_no_scan_workers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("narrow_ar.xyz");
        write_wide_xyz(&path, 65_535, &["Ar"]);
        let (reference, spawns) = read_counting_spawns(&path, Some(4));
        assert_eq!(spawns, 0);
        let (bytes, spawns) = read_counting_spawns(&path, None);
        assert_eq!(spawns, 0);
        assert!(bytes == reference);
    }

    /// The C entry maps 0 to the machine default and passes other counts on.
    #[cfg(feature = "capi")]
    #[test]
    fn the_c_read_passes_its_worker_count_to_the_scan() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wide_ar.xyz");
        write_wide_xyz(&path, 65_536, &["Ar"]);
        let path_c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        let read = |n_threads: Option<usize>| {
            let mut count = 0usize;
            SCAN_SPAWNS.with(|spawns| spawns.set(0));
            let handles = unsafe {
                match n_threads {
                    Some(n) => {
                        crate::ffi::rkr_read_chemfiles_n_threads(path_c.as_ptr(), &mut count, n)
                    }
                    None => crate::ffi::rkr_read_chemfiles(path_c.as_ptr(), &mut count),
                }
            };
            let spawns = SCAN_SPAWNS.with(|spawns| spawns.replace(0));
            assert!(!handles.is_null());
            assert_eq!(count, 1);
            unsafe { crate::ffi::free_rkr_frame_array(handles, count) };
            spawns
        };
        assert_eq!(read(Some(1)), 2);
        assert_eq!(read(Some(5)), 10);
        assert_eq!(read(Some(0)), 2 * default_scan_threads());
        assert_eq!(read(None), 2 * default_scan_threads());
    }

    #[test]
    fn guess_bonds_adds_water_topology() {
        let xyz = "\
3
water
O  0.000  0.000  0.000
H  0.957  0.000  0.000
H -0.240  0.927  0.000
";
        let plain = con_frames_from_memory(xyz, "XYZ").expect("plain");
        assert!(
            !plain[0].header.has_bonds(),
            "XYZ has no bonds unless guessed"
        );
        let opts = ChemfilesReadOpts {
            guess_bonds: true,
            ..ChemfilesReadOpts::default()
        };
        let guessed = con_frames_from_memory_with(xyz, "XYZ", &opts).expect("guess");
        let bonds = guessed[0].header.bonds();
        assert_eq!(bonds.len(), 2, "water should guess 2 O-H bonds");
    }

    #[test]
    fn residues_from_constructed_frame() {
        use chemfiles::Residue;
        let mut frame = Frame::new();
        frame.add_atom(&Atom::new("N"), [0.0, 0.0, 0.0], None);
        frame.add_atom(&Atom::new("CA"), [1.0, 0.0, 0.0], None);
        frame.add_atom(&Atom::new("C"), [2.0, 0.0, 0.0], None);
        let mut res = Residue::with_id("ALA", 7);
        res.add_atom(0);
        res.add_atom(1);
        res.add_atom(2);
        frame.add_residue(&res).expect("add residue");
        frame.set_cell(&UnitCell::new([10.0, 10.0, 10.0]));
        let con = con_frame_from_chemfiles(&frame).expect("convert");
        let residues = con
            .header
            .metadata
            .get(CHEMFILES_RESIDUES_KEY)
            .and_then(|v| v.as_array())
            .expect("residues");
        assert_eq!(residues.len(), 1);
        assert_eq!(
            residues[0].get("name").and_then(|v| v.as_str()),
            Some("ALA")
        );
        assert_eq!(residues[0].get("id").and_then(|v| v.as_i64()), Some(7));
        assert_eq!(
            residues[0]
                .get("atoms")
                .and_then(|v| v.as_array())
                .map(|a| a.len()),
            Some(3)
        );
    }

    #[test]
    fn extended_xyz_lattice_becomes_box_lengths() {
        let xyz = "\
1
Properties=species:S:1:pos:R:3 Lattice=\"2 0 0 0 2.5 0 0 0 3\"
Cu 0.00000000 0.00000000 0.00000000
";
        let frames = con_frames_from_memory(xyz, "XYZ").expect("xyz");
        let boxl = frames[0].header.boxl;
        assert!((boxl[0] - 2.0).abs() < 1e-6, "{boxl:?}");
        assert!((boxl[1] - 2.5).abs() < 1e-6, "{boxl:?}");
        assert!((boxl[2] - 3.0).abs() < 1e-6, "{boxl:?}");
        for angle in frames[0].header.angles {
            assert!((angle - 90.0).abs() < 1e-6, "{angle}");
        }
    }

    /// A triclinic cell that is open along `c`. `Lattice` holds the vectors
    /// a, b and c one after the other, and no number of it repeats at the
    /// mirrored place. Every number is exact in binary.
    const TRICLINIC_XYZ: &str = "\
3
Lattice=\"8.0 0.0 0.0 1.5 7.0 0.0 -0.75 2.25 9.0\" Properties=species:S:1:pos:R:3:forces:R:3 pbc=\"T T F\" energy=-12.625 time=0.5
O 0.25 0.5 0.75 0.125 -0.25 0.5
H 1.25 0.5 0.75 -1.0 0.0625 2.0
O 3.0 2.0 1.0 0.875 0.1875 -2.5
";
    const TRICLINIC_ROWS: [[f64; 3]; 3] = [[8.0, 0.0, 0.0], [1.5, 7.0, 0.0], [-0.75, 2.25, 9.0]];

    /// The same atoms without a cell.
    const MOLECULE_XYZ: &str = "\
3
Properties=species:S:1:pos:R:3:forces:R:3 pbc=\"F F F\" energy=-12.625 time=0.5
O 0.25 0.5 0.75 0.125 -0.25 0.5
H 1.25 0.5 0.75 -1.0 0.0625 2.0
O 3.0 2.0 1.0 0.875 0.1875 -2.5
";

    fn one_frame(text: &str) -> ConFrame {
        let mut frames = con_frames_from_memory(text, "XYZ").expect("extended XYZ");
        assert_eq!(frames.len(), 1);
        frames.remove(0)
    }

    /// One atom under the extended-XYZ comment line `keys`.
    fn one_atom(keys: &str) -> ConFrame {
        one_frame(&format!(
            "1\n{keys} Properties=species:S:1:pos:R:3\nCu 0.5 0.25 0.125\n"
        ))
    }

    fn extra<'a>(con: &'a ConFrame, name: &str) -> Option<&'a Value> {
        con.header
            .metadata
            .get(&format!("{CHEMFILES_EXTRA_PREFIX}{name}"))
    }

    /// The frame after one write and read as CON text.
    fn through_con_text(con: &ConFrame) -> ConFrame {
        let bytes = crate::writer::write_frames_to_vec(std::slice::from_ref(con)).expect("write");
        let text = String::from_utf8(bytes).expect("utf8");
        let mut frames = crate::iterators::frames_from_text(&text, None).expect("read back");
        assert_eq!(frames.len(), 1);
        frames.remove(0)
    }

    #[test]
    fn a_triclinic_cell_keeps_its_vectors_as_rows() {
        let turned_rows = [[6.0, 2.0, 0.5], [-1.5, 7.0, 0.25], [0.75, -2.25, 9.0]];
        let turned = one_atom("Lattice=\"6.0 2.0 0.5 -1.5 7.0 0.25 0.75 -2.25 9.0\"");
        for (con, rows) in [
            (one_frame(TRICLINIC_XYZ), TRICLINIC_ROWS),
            (turned, turned_rows),
        ] {
            assert_eq!(con.header.lattice_vectors(), Some(rows));
            assert_eq!(con.header.cell_matrix(), rows);
            // CON-cell.2: lines 3-4 describe the same cell.
            let (lengths, angles) = crate::types::lengths_and_angles(rows);
            for axis in 0..3 {
                assert!((con.header.boxl[axis] - lengths[axis]).abs() < 1e-12);
                assert!((con.header.angles[axis] - angles[axis]).abs() < 1e-12);
            }
            assert_eq!(
                through_con_text(&con).header.lattice_vectors(),
                Some(rows),
                "through CON text"
            );
        }
        assert_eq!(one_frame(MOLECULE_XYZ).header.lattice_vectors(), None);
    }

    #[test]
    fn periodicity_is_one_flag_per_axis() {
        const BULK: &str = "Lattice=\"8.0 0.0 0.0 1.5 7.0 0.0 -0.75 2.25 9.0\"";
        const SLAB: &str = "Lattice=\"8.0 0.0 0.0 0.0 7.0 0.0 0.0 0.0 0.0\"";
        const WIRE: &str = "Lattice=\"0.0 0.0 0.0 0.0 7.0 0.0 0.0 0.0 0.0\"";
        let none = [false; 3];
        let all = [true; 3];
        for (keys, expected) in [
            (BULK.to_string(), all),
            (format!("{BULK} pbc=\"T T F\""), [true, true, false]),
            (format!("{BULK} pbc=\"F T T\""), [false, true, true]),
            (
                format!("{BULK} pbc=\"False True False\""),
                [false, true, false],
            ),
            (format!("{BULK} pbc=[T,F,T]"), [true, false, true]),
            (format!("{BULK} pbc=\"F F F\""), none),
            (format!("{BULK} pbc=F"), none),
            (format!("{BULK} pbc=T"), all),
            (format!("{BULK} pbc"), all),
            (SLAB.to_string(), [true, true, false]),
            (format!("{SLAB} pbc=\"F T F\""), [false, true, false]),
            (WIRE.to_string(), [false, true, false]),
            (String::new(), none),
            ("pbc=\"F F F\"".to_string(), none),
        ] {
            let con = one_atom(&keys);
            assert_eq!(con.header.pbc(), Some(expected), "{keys}");
            assert_eq!(extra(&con, "pbc"), None, "{keys}");
        }
        assert_eq!(
            one_frame(TRICLINIC_XYZ).header.pbc(),
            Some([true, true, false])
        );
        assert_eq!(one_frame(MOLECULE_XYZ).header.pbc(), Some(none));
    }

    /// A `pbc` that the cell contradicts, or that is not made of logicals, is
    /// kept as it came. The flags then follow the cell.
    #[test]
    fn a_pbc_text_that_cannot_be_applied_is_kept() {
        const SLAB: &str = "Lattice=\"8 0 0 0 7 0 0 0 0\"";
        const BULK: &str = "Lattice=\"8 0 0 0 7 0 0 0 9\"";
        for (lattice, text, expected) in [
            (SLAB, "T T T", [true, true, false]),
            (SLAB, "F T T", [false, true, false]),
            ("", "T T T", [false; 3]),
            (BULK, "slab", [true; 3]),
            (BULK, "T F", [true; 3]),
            (BULK, "2", [true; 3]),
            (BULK, "", [true; 3]),
        ] {
            let con = one_atom(&format!("{lattice} pbc=\"{text}\""));
            assert_eq!(con.header.pbc(), Some(expected), "{lattice} {text}");
            assert_eq!(extra(&con, "pbc"), Some(&json!(text)), "{lattice} {text}");
        }
    }

    /// The angles at a vector of length zero are right angles, and the CON
    /// text of the frame gives the same cell back.
    #[test]
    fn a_cell_with_a_missing_vector_imports_and_survives_con_text() {
        for (keys, rows) in [
            (
                "Lattice=\"8.0 0.0 0.0 0.0 7.0 0.0 0.0 0.0 0.0\"",
                [[8.0, 0.0, 0.0], [0.0, 7.0, 0.0], [0.0; 3]],
            ),
            (
                "Lattice=\"8.0 0.0 0.0 1.5 7.0 0.0 0.0 0.0 0.0\"",
                [[8.0, 0.0, 0.0], [1.5, 7.0, 0.0], [0.0; 3]],
            ),
            (
                "Lattice=\"0.0 0.0 0.0 1.5 7.0 0.0 0.0 2.0 9.0\"",
                [[0.0; 3], [1.5, 7.0, 0.0], [0.0, 2.0, 9.0]],
            ),
        ] {
            let con = one_atom(keys);
            let periodic = rows.map(|row| row != [0.0; 3]);
            assert_eq!(con.header.lattice_vectors(), Some(rows), "{keys}");
            assert_eq!(con.header.pbc(), Some(periodic), "{keys}");
            for (axis, angle) in con.header.angles.iter().enumerate() {
                if !(periodic[(axis + 1) % 3] && periodic[(axis + 2) % 3]) {
                    assert_eq!(*angle, 90.0, "{keys} angle {axis}");
                }
            }
            let back = through_con_text(&con);
            assert_eq!(back.header.lattice_vectors(), Some(rows), "{keys}");
            assert_eq!(back.header.pbc(), Some(periodic), "{keys}");
            for (read, imported) in [
                (back.header.boxl, con.header.boxl),
                (back.header.angles, con.header.angles),
            ] {
                for axis in 0..3 {
                    assert!((read[axis] - imported[axis]).abs() < 1e-12, "{keys}");
                }
            }
        }
    }

    /// Every value of an extended-XYZ comment line reaches the import as text.
    #[test]
    fn numbers_and_logicals_in_an_extended_xyz_comment_are_typed() {
        for text in [TRICLINIC_XYZ, MOLECULE_XYZ] {
            let con = one_frame(text);
            assert_eq!(con.header.energy(), Some(-12.625));
            assert_eq!(con.header.time(), Some(0.5));
            assert_eq!(extra(&con, "energy"), None);
            assert_eq!(extra(&con, "time"), None);
            let back = through_con_text(&con);
            assert_eq!(back.header.energy(), Some(-12.625));
        }
        let con = one_atom("fmax=1.5e-2 frame=12 converged=T neb_bead=3 generator=relaxer");
        assert_eq!(con.header.metadata.get(meta::FMAX), Some(&json!(0.015)));
        assert_eq!(con.header.frame_index(), Some(12));
        assert_eq!(con.header.metadata.get(meta::CONVERGED), Some(&json!(true)));
        assert_eq!(con.header.neb_bead(), Some(3));
        assert_eq!(
            con.header.metadata.get(meta::GENERATOR),
            Some(&json!("relaxer"))
        );
    }

    /// A reserved key of a number holds a finite number (CON line 2, clause
    /// 19), so any other text stays an extra.
    #[test]
    fn text_that_is_not_the_reserved_type_stays_an_extra() {
        let con = one_atom("energy=unknown time=nan fmax=inf frame=-2 bead=1.5 converged=maybe");
        for (name, text, key) in [
            ("energy", "unknown", meta::ENERGY),
            ("time", "nan", meta::TIME),
            ("fmax", "inf", meta::FMAX),
            ("bead", "1.5", meta::NEB_BEAD),
            ("converged", "maybe", meta::CONVERGED),
        ] {
            assert_eq!(extra(&con, name), Some(&json!(text)), "{name}");
            assert!(!con.header.metadata.contains_key(key), "{key}");
        }
        assert_eq!(extra(&con, "frame"), Some(&json!("-2")));
        // The step of the trajectory, as for a file without the key.
        assert_eq!(con.header.frame_index(), Some(0));
        through_con_text(&con);
    }

    /// Two names of one key do not overwrite each other, in either order.
    #[test]
    fn a_key_keeps_its_own_name_before_an_alias() {
        for keys in [
            "energy=-1.5 total_energy=-2.5 potential_energy=-3.5",
            "potential_energy=-3.5 total_energy=-2.5 energy=-1.5",
        ] {
            let con = one_atom(keys);
            assert_eq!(con.header.energy(), Some(-1.5), "{keys}");
            assert_eq!(extra(&con, "energy"), None, "{keys}");
            assert_eq!(extra(&con, "total_energy"), Some(&json!("-2.5")), "{keys}");
            assert_eq!(
                extra(&con, "potential_energy"),
                Some(&json!("-3.5")),
                "{keys}"
            );
        }
        let con = one_atom("total_energy=-2.5");
        assert_eq!(con.header.energy(), Some(-2.5));
        assert_eq!(extra(&con, "total_energy"), None);
    }

    /// Forces by atom id, which is the chemfiles index of the atom.
    fn forces_by_id(con: &ConFrame) -> Vec<Option<[f64; 3]>> {
        let mut forces = vec![None; con.atom_data.len()];
        for atom in &con.atom_data {
            forces[atom.atom_id as usize] = atom.force();
        }
        forces
    }

    const XYZ_FORCES: [Option<[f64; 3]>; 3] = [
        Some([0.125, -0.25, 0.5]),
        Some([-1.0, 0.0625, 2.0]),
        Some([0.875, 0.1875, -2.5]),
    ];

    /// The forces that chemfiles itself reads from `text`.
    fn chemfiles_forces(text: &str) -> Vec<Option<[f64; 3]>> {
        let mut reader =
            chemfiles::MemoryTrajectoryReader::new(text.as_bytes(), "XYZ").expect("open");
        let mut frame = Frame::new();
        reader.read(&mut frame).expect("read");
        (0..frame.size())
            .map(|index| match frame.atom(index).get("forces") {
                Some(Property::Vector3D(force)) => Some(force),
                other => panic!("atom {index}: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn extended_xyz_forces_become_the_forces_section() {
        for text in [TRICLINIC_XYZ, MOLECULE_XYZ] {
            // chemfiles adds the decimals of a number one by one, so `0.875`
            // arrives as 0.8750000000000001. Each decimal costs a division
            // and an addition, and each of them rounds by at most half an
            // epsilon. The file has four decimals at most.
            let forces = chemfiles_forces(text);
            assert_eq!(forces.len(), XYZ_FORCES.len());
            for (read, written) in forces.iter().zip(XYZ_FORCES) {
                for (read, written) in read.unwrap().into_iter().zip(written.unwrap()) {
                    assert!(
                        (read - written).abs() <= 4.0 * f64::EPSILON * written.abs(),
                        "{read} {written}"
                    );
                }
            }

            let con = one_frame(text);
            assert!(con.has_forces());
            assert!(!con.has_velocities());
            // O and H alternate in the file, so the grouped order differs.
            let ids: Vec<u64> = con.atom_data.iter().map(|atom| atom.atom_id).collect();
            assert_eq!(ids, [0, 2, 1]);
            assert_eq!(forces_by_id(&con), forces);
            assert_eq!(con.forces.nrows(), 3);
            assert_eq!(Some(con.forces.as_f64_row(1)), forces[2]);
            assert!(!con.header.metadata.contains_key(CHEMFILES_ATOM_PROPS_KEY));
            let back = through_con_text(&con);
            assert_eq!(forces_by_id(&back), forces);
        }
    }

    #[test]
    fn forces_and_velocities_are_both_kept() {
        let mut frame = Frame::new();
        frame.add_velocities();
        for (index, symbol) in ["O", "H", "O"].into_iter().enumerate() {
            let mut atom = Atom::new(symbol);
            atom.set("forces", XYZ_FORCES[index].unwrap());
            atom.set("tag", index as f64);
            let speed = 0.5 * index as f64;
            frame.add_atom(&atom, [index as f64, 0.0, 0.0], Some([speed, -speed, 1.0]));
        }
        let con = con_frame_from_chemfiles(&frame).expect("convert");
        for con in [&con, &through_con_text(&con)] {
            assert!(con.has_velocities());
            assert_eq!(forces_by_id(con), XYZ_FORCES);
            assert_eq!([con.velocities.nrows(), con.forces.nrows()], [3, 3]);
            for (row, atom) in con.atom_data.iter().enumerate() {
                let speed = 0.5 * atom.atom_id as f64;
                assert_eq!(atom.velocity(), Some([speed, -speed, 1.0]));
                assert_eq!(con.velocities.as_f64_row(row), [speed, -speed, 1.0]);
                assert_eq!(Some(con.forces.as_f64_row(row)), atom.force());
            }
        }
        // The other property stays in the bag, by chemfiles index.
        assert_eq!(
            con.header.metadata.get(CHEMFILES_ATOM_PROPS_KEY),
            Some(&json!([{"tag": 0.0}, {"tag": 1.0}, {"tag": 2.0}]))
        );
    }

    /// Without forces and other properties the atoms come from the fast scan.
    #[test]
    fn imported_velocities_fill_their_column() {
        let mut frame = Frame::new();
        frame.add_velocities();
        for (index, symbol) in ["O", "H", "O"].into_iter().enumerate() {
            let speed = 0.5 * index as f64;
            let velocity = Some([speed, -speed, 1.0]);
            frame.add_atom(&Atom::new(symbol), [index as f64, 0.0, 0.0], velocity);
        }
        let con = con_frame_from_chemfiles(&frame).expect("convert");
        assert!(!con.has_forces());
        assert_eq!([con.velocities.nrows(), con.forces.nrows()], [3, 0]);
        let ids: Vec<u64> = con.atom_data.iter().map(|atom| atom.atom_id).collect();
        assert_eq!(ids, [0, 2, 1]);
        for (row, atom) in con.atom_data.iter().enumerate() {
            let speed = 0.5 * atom.atom_id as f64;
            assert_eq!(atom.velocity(), Some([speed, -speed, 1.0]));
            assert_eq!(con.velocities.as_f64_row(row), [speed, -speed, 1.0]);
        }
    }

    /// CON has no gap inside a section, so forces of some atoms only stay
    /// per-atom properties.
    #[test]
    fn forces_of_some_atoms_stay_in_the_property_bag() {
        let mut frame = Frame::new();
        let mut first = Atom::new("Cu");
        first.set("forces", [1.0, 2.0, 3.0]);
        frame.add_atom(&first, [0.0; 3], None);
        frame.add_atom(&Atom::new("Cu"), [1.0, 0.0, 0.0], None);
        let con = con_frame_from_chemfiles(&frame).expect("convert");
        assert!(!con.has_forces());
        assert_eq!(
            con.header.metadata.get(CHEMFILES_ATOM_PROPS_KEY),
            Some(&json!([{"forces": [1.0, 2.0, 3.0]}, {}]))
        );
    }

    /// Out through the extended-XYZ writer and in again.
    ///
    /// The writer prints ten decimals, so a number moves by at most half a
    /// unit in the tenth, 5e-11, plus the rounding of its binary64.
    #[test]
    fn an_exported_extended_xyz_reads_back_as_the_same_frame() {
        let third = 1.0 / 3.0;
        let uneven = format!(
            "2\nLattice=\"{a} {third} 0.1 -1.7 6.9 {third} 0.7 -2.1 {c}\" \
             Properties=species:S:1:pos:R:3:forces:R:3 pbc=\"F T T\" energy={e}\n\
             Cu {third} 0.1 0.2 {third} -0.7 0.3\nH 1.1 2.2 {c} -0.1 1e-7 {a}\n",
            a = 20.0 * third,
            c = 9.0 + third,
            e = -1234.0 - third,
        );
        for text in [TRICLINIC_XYZ, MOLECULE_XYZ, uneven.as_str()] {
            let con = one_frame(text);
            let mut bytes = Vec::new();
            crate::export_xyz::write_frame_extxyz(&mut bytes, &con, "energy").expect("export");
            let back = one_frame(std::str::from_utf8(&bytes).expect("utf8"));
            let near = |left: f64, right: f64| {
                assert!((left - right).abs() <= 5.1e-11, "{left} {right}\n{text}");
            };

            assert_eq!(back.header.pbc(), con.header.pbc());
            near(back.header.energy().unwrap(), con.header.energy().unwrap());
            match (back.header.lattice_vectors(), con.header.lattice_vectors()) {
                (Some(left), Some(right)) => {
                    for (left, right) in left.iter().flatten().zip(right.iter().flatten()) {
                        near(*left, *right);
                    }
                }
                (left, right) => assert_eq!(left, right),
            }
            assert_eq!(back.atom_data.len(), con.atom_data.len());
            for index in 0..con.atom_data.len() {
                assert_eq!(back.atom_data[index].symbol, con.atom_data[index].symbol);
                let pairs = [
                    (back.xyz_at(index), con.xyz_at(index)),
                    (
                        back.atom_data[index].force().expect("force"),
                        con.atom_data[index].force().expect("force"),
                    ),
                ];
                for (left, right) in pairs {
                    for axis in 0..3 {
                        near(left[axis], right[axis]);
                    }
                }
            }
        }
    }

    /// Identical atoms must share one symbol and must not allocate a heap
    /// block per atom. The old import cloned a name, a type, and a JSON
    /// sidecar for every atom, which was several allocations each.
    #[cfg(all(feature = "mimalloc-allocator", not(feature = "static_system_alloc")))]
    #[test]
    fn uniform_import_allocates_less_than_once_per_atom() {
        let n = 2048usize;
        let mut frame = Frame::new();
        frame.resize(n);
        {
            let pos = frame.positions_mut();
            for (index, row) in pos.iter_mut().enumerate() {
                *row = [index as f64, 0.0, 1.0];
            }
        }
        for index in 0..n {
            frame.atom_mut(index).set_name("Cu");
            frame.atom_mut(index).set_atomic_type("Cu");
        }
        let before = mimalloc_mallocs();
        let con = con_frame_from_chemfiles(&frame).expect("import");
        let after = mimalloc_mallocs();
        let delta = after.saturating_sub(before);
        let shared = Arc::clone(&con.atom_data[0].symbol);
        assert!(
            con.atom_data
                .iter()
                .all(|atom| Arc::ptr_eq(&atom.symbol, &shared)),
            "identical symbols were not one allocation"
        );
        assert!(
            !con.header.metadata.contains_key(CHEMFILES_ATOM_NAMES_KEY),
            "a uniform frame stored a name string per atom"
        );
        assert_eq!(con.x_at(3), 3.0);
        assert!(
            delta < n as u64,
            "bridge allocated {delta} times for {n} identical atoms (limit {n})"
        );
    }

    #[cfg(all(feature = "mimalloc-allocator", not(feature = "static_system_alloc")))]
    fn mimalloc_mallocs() -> u64 {
        // mimalloc 3 keeps malloc_count on the thread heap until collect.
        mimalloc::collect(false);
        let stats = mimalloc::stats_json().expect("mimalloc stats");
        let rest = stats
            .as_str()
            .split_once("\"malloc_count\":")
            .expect("mimalloc stats have no malloc_count")
            .1;
        let digits: String = rest
            .chars()
            .skip_while(|c| c.is_whitespace())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        digits.parse().expect("malloc_count is not a number")
    }
}
