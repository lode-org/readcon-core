// Sequence views over `PyConFrame::inner`.
//
// Included from `python.rs` so these items share that module.

use std::sync::Arc;

use pyo3::exceptions::PyIndexError;
#[cfg(feature = "race-hooks")]
use pyo3::sync::MutexExt;
use pyo3::types::PySliceIndices;

use crate::storage_dtype::{FloatArray1, FloatArray2, StorageDtypes};
use crate::types::{
    FrameHeader, FrameMeta, PreboxHeader, SECTION_CHARGES, SECTION_DISPLACEMENTS, SECTION_ENERGIES,
    SECTION_FORCES, SECTION_MAGMOMS, SECTION_SPINS, SECTION_SPREADS, SECTION_VELOCITIES,
};

/// One atom, in the order the frame currently stores it.
#[derive(Clone, Debug)]
struct AtomSnap {
    symbol: String,
    x: f64,
    y: f64,
    z: f64,
    fixed: [bool; 3],
    atom_id: u64,
    mass: f64,
    velocity: Option<[f64; 3]>,
    force: Option<[f64; 3]>,
    energy: Option<f64>,
    charge: Option<f64>,
    spin: Option<f64>,
    magmom: Option<[f64; 3]>,
    displacement: Option<[f64; 3]>,
    spread: Option<[f64; 3]>,
    /// Index in this frame's cached `Atom` list the snapshot was read from.
    /// A rebuild keeps that object, so a held `frame.atoms[i]` stays attached.
    origin: Option<usize>,
}

fn snap_from_datum(atom: &PyAtomDatum) -> AtomSnap {
    let velocity = if atom.has_velocity() {
        Some([
            atom.vx.unwrap_or(0.0),
            atom.vy.unwrap_or(0.0),
            atom.vz.unwrap_or(0.0),
        ])
    } else {
        None
    };
    let force = if atom.has_forces() {
        Some([
            atom.fx.unwrap_or(0.0),
            atom.fy.unwrap_or(0.0),
            atom.fz.unwrap_or(0.0),
        ])
    } else {
        None
    };
    let magmom = if atom.mx.is_some() && atom.my.is_some() && atom.mz.is_some() {
        Some([
            atom.mx.unwrap_or(0.0),
            atom.my.unwrap_or(0.0),
            atom.mz.unwrap_or(0.0),
        ])
    } else {
        None
    };
    let displacement = if atom.has_displacement() {
        Some([
            atom.dx.unwrap_or(0.0),
            atom.dy.unwrap_or(0.0),
            atom.dz.unwrap_or(0.0),
        ])
    } else {
        None
    };
    let spread = if atom.has_spread() {
        Some([
            atom.sx.unwrap_or(0.0),
            atom.sy.unwrap_or(0.0),
            atom.sz.unwrap_or(0.0),
        ])
    } else {
        None
    };
    AtomSnap {
        symbol: atom.symbol.clone(),
        x: atom.read_coord(0),
        y: atom.read_coord(1),
        z: atom.read_coord(2),
        fixed: atom.fixed,
        atom_id: atom.atom_id,
        mass: atom.mass.unwrap_or(0.0),
        velocity,
        force,
        energy: atom.energy,
        charge: atom.charge,
        spin: atom.spin,
        magmom,
        displacement,
        spread,
        origin: None,
    }
}

fn datum_from_snap(snap: &AtomSnap) -> PyAtomDatum {
    let (vx, vy, vz) = match snap.velocity {
        Some([x, y, z]) => (Some(x), Some(y), Some(z)),
        None => (None, None, None),
    };
    let (fx, fy, fz) = match snap.force {
        Some([x, y, z]) => (Some(x), Some(y), Some(z)),
        None => (None, None, None),
    };
    let (mx, my, mz) = match snap.magmom {
        Some([x, y, z]) => (Some(x), Some(y), Some(z)),
        None => (None, None, None),
    };
    let (dx, dy, dz) = match snap.displacement {
        Some([x, y, z]) => (Some(x), Some(y), Some(z)),
        None => (None, None, None),
    };
    let (sx, sy, sz) = match snap.spread {
        Some([x, y, z]) => (Some(x), Some(y), Some(z)),
        None => (None, None, None),
    };
    PyAtomDatum {
        symbol: snap.symbol.clone(),
        x: snap.x,
        y: snap.y,
        z: snap.z,
        fixed: snap.fixed,
        atom_id: snap.atom_id,
        mass: Some(snap.mass),
        vx,
        vy,
        vz,
        fx,
        fy,
        fz,
        energy: snap.energy,
        charge: snap.charge,
        spin: snap.spin,
        mx,
        my,
        mz,
        dx,
        dy,
        dz,
        sx,
        sy,
        sz,
        coord: None,
        edits: 0,
    }
}

fn snap_from_bound(obj: &Bound<'_, PyAny>) -> PyResult<AtomSnap> {
    if let Ok(view) = obj.cast::<PyAtomView>() {
        return view.get().snapshot(obj.py());
    }
    match atom_datum(obj) {
        Some(atom) => Ok(snap_from_datum(&atom?)),
        None => Err(PyTypeError::new_err(
            "expected a readcon.Atom or readcon.AtomView",
        )),
    }
}

fn snaps_from_iterable(obj: &Bound<'_, PyAny>) -> PyResult<Vec<AtomSnap>> {
    let iter = PyIterator::from_object(obj)?;
    let mut out = Vec::new();
    for item in iter {
        out.push(snap_from_bound(&item?)?);
    }
    Ok(out)
}

/// `snap_from_bound` leaves `origin` empty. Pair each snapshot with the
/// index of `frame`'s cached `Atom` when the item is that object.
fn snaps_for_assign(
    frame: &Py<PyConFrame>,
    py: Python<'_>,
    obj: &Bound<'_, PyAny>,
) -> PyResult<Vec<(AtomSnap, Option<usize>)>> {
    let iter = PyIterator::from_object(obj)?;
    let mut out = Vec::new();
    for item in iter {
        let item = item?;
        let snap = snap_from_bound(&item)?;
        let origin = shared(frame.bind(py))?.cached_atom_index(py, &item);
        out.push((snap, origin));
    }
    Ok(out)
}

/// Keep `origin` when this assignment writes the cached `Atom` back into
/// the slot it already occupies. A different slot, a new `Atom`, a view,
/// or another frame's `Atom` stays empty.
fn carry_own_slot(snap: &mut AtomSnap, origin: Option<usize>, dest: usize) {
    if origin == Some(dest) {
        snap.origin = Some(dest);
    }
}

fn row_opt(arr: &FloatArray2, index: usize, n: usize) -> Option<[f64; 3]> {
    if n > 0 && arr.nrows() == n {
        Some(arr.as_f64_row(index))
    } else {
        None
    }
}

fn scalar_opt(arr: &FloatArray1, index: usize, n: usize, fallback: Option<f64>) -> Option<f64> {
    if n > 0 && arr.len() == n {
        Some(arr.get_f64(index))
    } else {
        fallback
    }
}

fn mass_at(frame: &ConFrame, index: usize) -> f64 {
    let n = frame.atom_data.len();
    if frame.masses.len() == n {
        return frame.masses.get_f64(index);
    }
    let mut off = 0usize;
    for (ti, &count) in frame.header.natms_per_type.iter().enumerate() {
        if index < off + count {
            return frame.header.masses_per_type.get(ti).copied().unwrap_or(0.0);
        }
        off += count;
    }
    0.0
}

fn snap_from_frame(frame: &ConFrame, index: usize) -> AtomSnap {
    let n = frame.atom_data.len();
    let atom = &frame.atom_data[index];
    let [x, y, z] = if n > 0 && frame.positions.nrows() == n {
        frame.positions.as_f64_row(index)
    } else {
        // The column was moved into the store or a NumPy view. Callers
        // that can see that buffer fill these in afterwards.
        [0.0; 3]
    };
    AtomSnap {
        symbol: atom.symbol.to_string(),
        x,
        y,
        z,
        fixed: atom.fixed(),
        atom_id: if frame.atom_ids.len() == n {
            frame.atom_ids[index]
        } else {
            atom.atom_id
        },
        mass: mass_at(frame, index),
        velocity: row_opt(&frame.velocities, index, n).or_else(|| atom.velocity()),
        force: row_opt(&frame.forces, index, n).or_else(|| atom.force()),
        energy: scalar_opt(&frame.atom_energies, index, n, atom.energy()),
        charge: scalar_opt(&frame.charges, index, n, atom.charge()),
        spin: scalar_opt(&frame.spins, index, n, atom.spin()),
        magmom: row_opt(&frame.magmoms, index, n).or_else(|| atom.magmom()),
        displacement: row_opt(&frame.displacements, index, n).or_else(|| atom.displacement()),
        spread: row_opt(&frame.spreads, index, n).or_else(|| atom.spread()),
        origin: None,
    }
}

fn snaps_from_frame(frame: &ConFrame) -> Vec<AtomSnap> {
    (0..frame.atom_data.len())
        .map(|index| snap_from_frame(frame, index))
        .collect()
}

fn same_physical_atom(a: &AtomSnap, b: &AtomSnap) -> bool {
    a.symbol == b.symbol
        && a.x == b.x
        && a.y == b.y
        && a.z == b.z
        && a.fixed == b.fixed
        && a.mass == b.mass
        && a.velocity == b.velocity
        && a.force == b.force
}

fn opt3(v: Option<[f64; 3]>) -> [f64; 3] {
    v.unwrap_or([0.0; 3])
}

fn set_row_component(
    arr: &mut FloatArray2,
    n: usize,
    index: usize,
    axis: usize,
    value: f64,
    kind: crate::storage_dtype::ElementKind,
) -> [f64; 3] {
    if arr.nrows() != n {
        *arr = FloatArray2::zeros(kind, n, 3);
    }
    let mut row = arr.as_f64_row(index);
    row[axis] = value;
    arr.set_f64_row(index, row);
    arr.as_f64_row(index)
}

fn set_scalar_value(
    arr: &mut FloatArray1,
    n: usize,
    index: usize,
    value: f64,
    kind: crate::storage_dtype::ElementKind,
) -> f64 {
    if arr.len() != n {
        *arr = FloatArray1::zeros(kind, n);
    }
    arr.set_f64(index, value);
    arr.get_f64(index)
}

#[allow(clippy::too_many_arguments)]
fn try_build_grouped(
    cell: [f64; 3],
    angles: [f64; 3],
    prebox: &[String; 2],
    postbox: &[String; 2],
    metadata: BTreeMap<String, Value>,
    snaps: &[AtomSnap],
) -> Result<(ConFrame, Vec<usize>), ParseError> {
    let mut builder = ConFrameBuilder::new(cell, angles);
    builder
        .prebox_header(prebox[0].as_str())
        .postbox_header(postbox.clone())
        .metadata(metadata);
    for snap in snaps {
        builder.add_atom(
            &snap.symbol,
            snap.x,
            snap.y,
            snap.z,
            snap.fixed,
            snap.atom_id,
            snap.mass,
        );
        if let Some(v) = snap.velocity {
            builder.with_velocity(v);
        }
        if let Some(f) = snap.force {
            builder.with_force(f);
        }
        if let Some(e) = snap.energy {
            builder.with_energy(e);
        }
        if let Some(c) = snap.charge {
            builder.with_charge(c);
        }
        if let Some(s) = snap.spin {
            builder.with_spin(s);
        }
        if let Some(m) = snap.magmom {
            builder.with_magmom(m);
        }
        if let Some(d) = snap.displacement {
            builder.with_displacement(d);
        }
        if let Some(s) = snap.spread {
            builder.with_spread(s);
        }
    }
    let (mut frame, order) = builder.build_with_permutation()?;
    frame.sync_atom_data_from_arrays();
    Ok((frame, order))
}

fn build_ungrouped(
    cell: [f64; 3],
    angles: [f64; 3],
    prebox: &[String; 2],
    postbox: &[String; 2],
    metadata: BTreeMap<String, Value>,
    snaps: &[AtomSnap],
) -> ConFrame {
    let n = snaps.len();
    let has_vel = snaps.iter().any(|s| s.velocity.is_some());
    let has_frc = snaps.iter().any(|s| s.force.is_some());
    let has_eng = snaps.iter().any(|s| s.energy.is_some());
    let has_chg = snaps.iter().any(|s| s.charge.is_some());
    let has_spn = snaps.iter().any(|s| s.spin.is_some());
    let has_mag = snaps.iter().any(|s| s.magmom.is_some());
    let has_dsp = snaps.iter().any(|s| s.displacement.is_some());
    let has_spr = snaps.iter().any(|s| s.spread.is_some());
    let dt = StorageDtypes::from_metadata(&metadata).unwrap_or_default();
    let mut positions = FloatArray2::zeros(dt.positions, n, 3);
    let mut velocities = FloatArray2::zeros(dt.velocities, if has_vel { n } else { 0 }, 3);
    let mut forces = FloatArray2::zeros(dt.forces, if has_frc { n } else { 0 }, 3);
    let mut atom_energies = FloatArray1::zeros(dt.energies, if has_eng { n } else { 0 });
    let mut charges = FloatArray1::zeros(dt.energies, if has_chg { n } else { 0 });
    let mut spins = FloatArray1::zeros(dt.energies, if has_spn { n } else { 0 });
    let mut magmoms = FloatArray2::zeros(dt.forces, if has_mag { n } else { 0 }, 3);
    let mut displacements = FloatArray2::zeros(dt.forces, if has_dsp { n } else { 0 }, 3);
    let mut spreads = FloatArray2::zeros(dt.forces, if has_spr { n } else { 0 }, 3);
    let mut masses = FloatArray1::zeros(dt.masses, n);
    let mut id_buf = vec![0u64; n];
    let mut atom_data = Vec::with_capacity(n);
    let mut natms_per_type: Vec<usize> = Vec::new();
    let mut masses_per_type: Vec<f64> = Vec::new();
    let mut last_symbol: Option<String> = None;

    for (i, snap) in snaps.iter().enumerate() {
        positions.set_f64_row(i, [snap.x, snap.y, snap.z]);
        let xyz = positions.as_f64_row(i);
        let velocity = if has_vel {
            velocities.set_f64_row(i, opt3(snap.velocity));
            Some(velocities.as_f64_row(i))
        } else {
            None
        };
        let force = if has_frc {
            forces.set_f64_row(i, opt3(snap.force));
            Some(forces.as_f64_row(i))
        } else {
            None
        };
        let energy = if has_eng {
            let v = set_scalar_value(
                &mut atom_energies,
                n,
                i,
                snap.energy.unwrap_or(0.0),
                dt.energies,
            );
            Some(v)
        } else {
            None
        };
        let charge = if has_chg {
            Some(set_scalar_value(
                &mut charges,
                n,
                i,
                snap.charge.unwrap_or(0.0),
                dt.energies,
            ))
        } else {
            None
        };
        let spin = if has_spn {
            Some(set_scalar_value(
                &mut spins,
                n,
                i,
                snap.spin.unwrap_or(0.0),
                dt.energies,
            ))
        } else {
            None
        };
        let magmom = if has_mag {
            magmoms.set_f64_row(i, opt3(snap.magmom));
            Some(magmoms.as_f64_row(i))
        } else {
            None
        };
        let displacement = if has_dsp {
            displacements.set_f64_row(i, opt3(snap.displacement));
            Some(displacements.as_f64_row(i))
        } else {
            None
        };
        let spread = if has_spr {
            spreads.set_f64_row(i, opt3(snap.spread));
            Some(spreads.as_f64_row(i))
        } else {
            None
        };
        let mass = set_scalar_value(&mut masses, n, i, snap.mass, dt.masses);
        id_buf[i] = snap.atom_id;
        if last_symbol.as_ref() == Some(&snap.symbol) {
            if let Some(last) = natms_per_type.last_mut() {
                *last += 1;
            }
        } else {
            last_symbol = Some(snap.symbol.clone());
            natms_per_type.push(1);
            masses_per_type.push(mass);
        }
        atom_data.push(AtomDatum::with_sections(
            Arc::<str>::from(snap.symbol.as_str()),
            xyz[0],
            xyz[1],
            xyz[2],
            snap.fixed,
            snap.atom_id,
            velocity,
            force,
            energy,
            charge,
            spin,
            magmom,
            displacement,
            spread,
        ));
    }

    let mut sections = Vec::new();
    if has_vel {
        sections.push(SECTION_VELOCITIES.to_string());
    }
    if has_frc {
        sections.push(SECTION_FORCES.to_string());
    }
    if has_eng {
        sections.push(SECTION_ENERGIES.to_string());
    }
    if has_chg {
        sections.push(SECTION_CHARGES.to_string());
    }
    if has_spn {
        sections.push(SECTION_SPINS.to_string());
    }
    if has_mag {
        sections.push(SECTION_MAGMOMS.to_string());
    }
    if has_dsp {
        sections.push(SECTION_DISPLACEMENTS.to_string());
    }
    if has_spr {
        sections.push(SECTION_SPREADS.to_string());
    }
    let strict_validation = matches!(metadata.get(meta::VALIDATE), Some(Value::Bool(true)));
    let sections_declared = metadata.contains_key(meta::SECTIONS) || !sections.is_empty();
    ConFrame {
        header: FrameHeader {
            prebox_header: PreboxHeader::new(prebox[0].clone()),
            boxl: cell,
            angles,
            postbox_header: postbox.clone(),
            natm_types: natms_per_type.len(),
            natms_per_type,
            masses_per_type,
            spec_version: crate::CON_SPEC_VERSION,
            metadata: FrameMeta::from_map(metadata),
            sections,
            strict_validation,
            sections_declared,
            ids_from_file: false,
        },
        atom_data,
        column_tails: Vec::new(),
        sequential_plain: false,
        positions,
        velocities: velocities.into(),
        forces: forces.into(),
        atom_energies: atom_energies.into(),
        charges: charges.into(),
        spins: spins.into(),
        magmoms: magmoms.into(),
        displacements: displacements.into(),
        spreads: spreads.into(),
        masses,
        atom_ids: ndarray::Array1::from_vec(id_buf).into_shared(),
    }
}

fn frame_for_storage(
    cell: [f64; 3],
    angles: [f64; 3],
    prebox: &[String; 2],
    postbox: &[String; 2],
    metadata: BTreeMap<String, Value>,
    snaps: &[AtomSnap],
) -> PyResult<ConFrame> {
    frame_for_storage_with_order(cell, angles, prebox, postbox, metadata, snaps)
        .map(|(frame, _order)| frame)
}

/// The stored frame and `order[i]`, the stored index of `snaps[i]`.
fn frame_for_storage_with_order(
    cell: [f64; 3],
    angles: [f64; 3],
    prebox: &[String; 2],
    postbox: &[String; 2],
    metadata: BTreeMap<String, Value>,
    snaps: &[AtomSnap],
) -> PyResult<(ConFrame, Vec<usize>)> {
    match try_build_grouped(cell, angles, prebox, postbox, metadata.clone(), snaps) {
        Ok(built) => Ok(built),
        Err(ParseError::MassMismatch { .. }) => Ok((
            build_ungrouped(cell, angles, prebox, postbox, metadata, snaps),
            (0..snaps.len()).collect(),
        )),
        Err(e) => Err(PyValueError::new_err(e.to_string())),
    }
}

fn slice_indices(slice: &Bound<'_, PySlice>, len: usize) -> PyResult<PySliceIndices> {
    slice.indices(len as isize)
}

impl PyConFrame {
    fn store(&self) -> &ConFrame {
        self.inner
            .as_ref()
            .unwrap_or_else(|| panic!("ConFrame atom store missing"))
    }

    fn store_mut(&mut self) -> &mut ConFrame {
        self.inner
            .as_mut()
            .unwrap_or_else(|| panic!("ConFrame atom store missing"))
    }

    fn n_atoms(&self) -> usize {
        self.inner
            .as_ref()
            .map(|frame| frame.atom_data.len())
            .unwrap_or(0)
    }

    /// Drop the iterator's source substring. A later write would not emit it.
    fn note_mutated(&mut self) {
        self.source_text = None;
        self.source_coord_hash = None;
    }

    fn ensure_index(&self, index: usize) -> PyResult<()> {
        if index >= self.n_atoms() {
            Err(PyIndexError::new_err("ConFrame index out of range"))
        } else {
            Ok(())
        }
    }

    fn normalize_index(&self, index: isize) -> PyResult<usize> {
        let n = self.n_atoms() as isize;
        let i = if index < 0 { index + n } else { index };
        if i < 0 || i >= n {
            Err(PyIndexError::new_err("ConFrame index out of range"))
        } else {
            Ok(i as usize)
        }
    }

    /// Positions live in the Rust columns, not in a NumPy slab or owned view.
    fn columns_hold_positions(&self) -> bool {
        let Some(frame) = self.inner.as_ref() else {
            return false;
        };
        let n = frame.atom_data.len();
        self.slab.is_none() && self.xyz_owned.is_none() && (n == 0 || frame.positions.nrows() == n)
    }

    fn snap_unchecked(&self, py: Python<'_>, index: usize) -> AtomSnap {
        if self.atoms_ready.load(std::sync::atomic::Ordering::Acquire)
            && let Ok(item) = self.atoms.bind(py).get_item(index)
            && let Some(Ok(atom)) = atom_datum(&item)
        {
            return snap_from_datum(&atom);
        }
        let mut snap = self.store_snap_unchecked(index);
        let n = self.n_atoms();
        if n > 0 && self.store().positions.nrows() != n {
            let xyz = self.live_xyz(py, index);
            snap.x = xyz[0];
            snap.y = xyz[1];
            snap.z = xyz[2];
        }
        snap
    }

    /// Coordinates of one atom from the store, the slab, or the owned array.
    fn live_xyz(&self, py: Python<'_>, index: usize) -> [f64; 3] {
        if let Some(owned) = &self.xyz_owned
            && let Some(xyz) = load_numpy_triple(owned.bind(py), index * 3)
        {
            return xyz;
        }
        if let Some(slab) = &self.slab
            && let Some(xyz) =
                load_numpy_triple(slab.bind(py), (self.slab_index * self.n_atoms + index) * 3)
        {
            return xyz;
        }
        if let Some(store) = &self.store
            && let Some(xyz) = store.get().load_triple(self.slab_index, index)
        {
            return xyz;
        }
        if let Some(frame) = &self.inner
            && frame.positions.nrows() > index
        {
            return frame.xyz_at(index);
        }
        [0.0; 3]
    }

    fn store_snap_unchecked(&self, index: usize) -> AtomSnap {
        snap_from_frame(self.store(), index)
    }

    fn snapshot_atoms(&self, py: Python<'_>) -> PyResult<Vec<AtomSnap>> {
        if self.atoms_ready.load(std::sync::atomic::Ordering::Acquire) {
            let list = self.atoms.bind(py);
            return Ok(read_atom_list(list)?
                .into_iter()
                .enumerate()
                .map(|(i, atom)| {
                    let mut snap = snap_from_datum(&atom);
                    snap.origin = Some(i);
                    snap
                })
                .collect());
        }
        // Positions were moved into xyz, the slab, or the position store.
        // The column is empty, so the single-atom lookup fills coordinates.
        Ok((0..self.n_atoms())
            .map(|i| self.snap_unchecked(py, i))
            .collect())
    }

    /// Index of `obj` when it is one of this frame's cached `Atom` objects.
    fn cached_atom_index(&self, py: Python<'_>, obj: &Bound<'_, PyAny>) -> Option<usize> {
        if !self.atoms_ready.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        let atoms = self.atoms.bind(py);
        for index in 0..atoms.len() {
            let Ok(item) = atoms.get_item(index) else {
                return None;
            };
            if item.is(obj) {
                return Some(index);
            }
        }
        None
    }

    fn update_cached_atom(
        &self,
        py: Python<'_>,
        index: usize,
        update: impl FnOnce(&mut PyAtomDatum),
    ) -> PyResult<()> {
        if !self.atoms_ready.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        let item = self.atoms.bind(py).get_item(index)?;
        let atom = item.cast::<PyAtomDatum>()?;
        update(&mut *exclusive(atom)?);
        Ok(())
    }

    fn sync_cached_vec_atom(
        &self,
        py: Python<'_>,
        which: VecSection,
        index: usize,
    ) -> PyResult<()> {
        let snap = self.store_snap_unchecked(index);
        self.update_cached_atom(py, index, |atom| match which {
            VecSection::Velocity => {
                (atom.vx, atom.vy, atom.vz) = match snap.velocity {
                    Some([x, y, z]) => (Some(x), Some(y), Some(z)),
                    None => (None, None, None),
                };
            }
            VecSection::Force => {
                (atom.fx, atom.fy, atom.fz) = match snap.force {
                    Some([x, y, z]) => (Some(x), Some(y), Some(z)),
                    None => (None, None, None),
                };
            }
            VecSection::Magmom => {
                (atom.mx, atom.my, atom.mz) = match snap.magmom {
                    Some([x, y, z]) => (Some(x), Some(y), Some(z)),
                    None => (None, None, None),
                };
            }
            VecSection::Displacement => {
                (atom.dx, atom.dy, atom.dz) = match snap.displacement {
                    Some([x, y, z]) => (Some(x), Some(y), Some(z)),
                    None => (None, None, None),
                };
            }
            VecSection::Spread => {
                (atom.sx, atom.sy, atom.sz) = match snap.spread {
                    Some([x, y, z]) => (Some(x), Some(y), Some(z)),
                    None => (None, None, None),
                };
            }
        })
    }

    fn sync_cached_scalar_atom(
        &self,
        py: Python<'_>,
        which: ScalarSection,
        index: usize,
    ) -> PyResult<()> {
        let snap = self.store_snap_unchecked(index);
        self.update_cached_atom(py, index, |atom| match which {
            ScalarSection::Energy => atom.energy = snap.energy,
            ScalarSection::Charge => atom.charge = snap.charge,
            ScalarSection::Spin => atom.spin = snap.spin,
        })
    }

    fn dtypes(&self) -> StorageDtypes {
        let map = self.store().header.metadata.to_map();
        StorageDtypes::from_metadata(&map).unwrap_or_default()
    }

    fn replace_atoms(&mut self, py: Python<'_>, snaps: Vec<AtomSnap>) -> PyResult<()> {
        let meta = self.metadata_map(py)?;
        let (inner, order) = frame_for_storage_with_order(
            self.cell,
            self.angles,
            &self.prebox_header,
            &self.postbox_header,
            meta,
            &snaps,
        )?;
        let stored_snaps = snaps_from_frame(&inner);
        let old_atoms = self.atoms.bind(py).clone();
        let mut kept: Vec<Option<usize>> = vec![None; stored_snaps.len()];
        let mut claimed = vec![false; old_atoms.len()];
        for (snap, &at) in snaps.iter().zip(&order) {
            if let Some(origin) = snap.origin
                && origin < claimed.len()
                && !claimed[origin]
            {
                claimed[origin] = true;
                kept[at] = Some(origin);
            }
        }
        let atoms = PyList::empty(py);
        for (stored, origin) in stored_snaps.iter().zip(kept) {
            let datum = datum_from_snap(stored);
            match origin {
                Some(origin) => {
                    let item = old_atoms.get_item(origin)?;
                    *exclusive(item.cast::<PyAtomDatum>()?)? = datum;
                    atoms.append(item)?;
                }
                None => atoms.append(Py::new(py, datum)?)?,
            }
        }
        self.n_atoms = inner.atom_data.len();
        self.inner = Some(inner);
        self.slab = None;
        self.slab_index = 0;
        self.store = None;
        self.columns = pyo3::sync::PyOnceLock::new();
        self.xyz_owned = None;
        self.atoms = atoms.unbind();
        self.atoms_ready
            .store(true, std::sync::atomic::Ordering::Release);
        self.note_mutated();
        Ok(())
    }

    fn assemble_like(&self, py: Python<'_>, snaps: Vec<AtomSnap>) -> PyResult<Self> {
        let meta = self.metadata_map(py)?;
        let metadata = json_map_to_py_dict(py, &meta)?;
        let inner = frame_for_storage(
            self.cell,
            self.angles,
            &self.prebox_header,
            &self.postbox_header,
            meta,
            &snaps,
        )?;
        let atoms: Vec<PyAtomDatum> = snaps_from_frame(&inner)
            .iter()
            .map(datum_from_snap)
            .collect();
        Ok(Self {
            cell: self.cell,
            angles: self.angles,
            prebox_header: self.prebox_header.clone(),
            postbox_header: self.postbox_header.clone(),
            atoms: py_atoms_to_list(py, &atoms)?,
            atoms_ready: std::sync::atomic::AtomicBool::new(true),
            atoms_fills: std::sync::atomic::AtomicUsize::new(0),
            atoms_init: std::sync::Mutex::new(()),
            spec_version: self.spec_version,
            metadata,
            inner: Some(inner),
            n_atoms: snaps.len(),
            slab: None,
            slab_index: 0,
            store: None,
            columns: pyo3::sync::PyOnceLock::new(),
            xyz_owned: None,
            source_text: None,
            source_coord_hash: None,
            unwritten_major: self.unwritten_major,
        })
    }

    fn set_position_axis(
        &mut self,
        py: Python<'_>,
        index: usize,
        axis: usize,
        value: f64,
    ) -> PyResult<()> {
        self.ensure_index(index)?;
        let use_columns = self.columns_hold_positions();
        let n = self.n_atoms();
        let dt = self.dtypes();
        let cached_value = if use_columns {
            let frame = self.store_mut();
            let stored =
                set_row_component(&mut frame.positions, n, index, axis, value, dt.positions);
            stored[axis]
        } else {
            self.write_view_component(py, index, axis, value)?;
            if let Some(store) = &self.store {
                store
                    .get()
                    .store_component(self.slab_index, index, axis, value);
            }
            value
        };
        self.update_cached_atom(py, index, |atom| match axis {
            0 => atom.write_coord(0, cached_value),
            1 => atom.write_coord(1, cached_value),
            2 => atom.write_coord(2, cached_value),
            _ => {}
        })?;
        self.note_mutated();
        Ok(())
    }

    /// `read_con` keeps coordinates in the position store, a NumPy slab, or
    /// an owned array. Atoms store no pointer. Write that buffer so a view
    /// edit is what a later read of `xyz` sees.
    fn write_view_component(
        &self,
        py: Python<'_>,
        index: usize,
        axis: usize,
        value: f64,
    ) -> PyResult<()> {
        if let Some(owned) = &self.xyz_owned
            && index < self.n_atoms
        {
            store_numpy_component(owned.bind(py), index * 3 + axis, value)
                .map_err(|()| PyValueError::new_err("xyz is not contiguous"))?;
        }
        if let Some(slab) = &self.slab
            && index < self.n_atoms
        {
            let at = (self.slab_index * self.n_atoms + index) * 3 + axis;
            store_numpy_component(slab.bind(py), at, value)
                .map_err(|()| PyValueError::new_err("coordinate slab is not contiguous"))?;
        }
        Ok(())
    }

    fn set_vec_axis(
        &mut self,
        py: Python<'_>,
        which: VecSection,
        index: usize,
        axis: usize,
        value: Option<f64>,
    ) -> PyResult<()> {
        self.ensure_index(index)?;
        let n = self.n_atoms();
        let dt = self.dtypes();
        let absent = {
            let frame = self.store();
            let arr = vec_array(frame, which);
            value.is_none() && arr.nrows() != n
        };
        if absent {
            self.clear_vec_atom(which, index);
            self.sync_cached_vec_atom(py, which, index)?;
            self.note_mutated();
            return Ok(());
        }
        let (created, stored) = {
            let frame = self.store_mut();
            if matches!(which, VecSection::Velocity | VecSection::Force) {
                // A column view handed to Python shares the block. The row
                // store below would copy it and leave atom slots on the
                // view's block.
                frame.unshare_slot_columns();
            }
            let kind = vec_kind(which, &dt);
            let arr = vec_array_mut(frame, which);
            let created = arr.nrows() != n;
            let stored = set_row_component(arr, n, index, axis, value.unwrap_or(0.0), kind);
            (created, stored)
        };
        if created {
            self.fill_vec_section(which);
            for i in 0..n {
                self.sync_cached_vec_atom(py, which, i)?;
            }
        } else {
            self.write_vec_atom(which, index, stored);
            self.sync_cached_vec_atom(py, which, index)?;
        }
        self.columns = pyo3::sync::PyOnceLock::new();
        self.note_mutated();
        Ok(())
    }

    fn clear_vec_atom(&mut self, which: VecSection, index: usize) {
        let atom = &mut self.store_mut().atom_data[index];
        match which {
            VecSection::Velocity => atom.set_velocity(None),
            VecSection::Force => atom.set_force(None),
            VecSection::Magmom => atom.set_magmom(None),
            VecSection::Displacement => atom.set_displacement(None),
            VecSection::Spread => atom.set_spread(None),
        }
    }

    fn write_vec_atom(&mut self, which: VecSection, index: usize, row: [f64; 3]) {
        let atom = &mut self.store_mut().atom_data[index];
        match which {
            VecSection::Velocity => atom.set_velocity(Some(row)),
            VecSection::Force => atom.set_force(Some(row)),
            VecSection::Magmom => atom.set_magmom(Some(row)),
            VecSection::Displacement => atom.set_displacement(Some(row)),
            VecSection::Spread => atom.set_spread(Some(row)),
        }
    }

    fn fill_vec_section(&mut self, which: VecSection) {
        let n = self.n_atoms();
        for i in 0..n {
            let row = {
                let frame = self.store();
                vec_array(frame, which).as_f64_row(i)
            };
            self.write_vec_atom(which, i, row);
        }
    }

    fn set_scalar_axis(
        &mut self,
        py: Python<'_>,
        which: ScalarSection,
        index: usize,
        value: Option<f64>,
    ) -> PyResult<()> {
        self.ensure_index(index)?;
        let n = self.n_atoms();
        let kind = self.dtypes().energies;
        let absent = {
            let frame = self.store();
            value.is_none() && scalar_array(frame, which).len() != n
        };
        if absent {
            self.write_scalar_atom(which, index, None);
            self.sync_cached_scalar_atom(py, which, index)?;
            self.note_mutated();
            return Ok(());
        }
        let (created, stored) = {
            let frame = self.store_mut();
            let arr = scalar_array_mut(frame, which);
            let created = arr.len() != n;
            let stored = set_scalar_value(arr, n, index, value.unwrap_or(0.0), kind);
            (created, stored)
        };
        if created {
            for i in 0..n {
                let v = {
                    let frame = self.store();
                    scalar_array(frame, which).get_f64(i)
                };
                self.write_scalar_atom(which, i, Some(v));
                self.sync_cached_scalar_atom(py, which, i)?;
            }
        } else {
            self.write_scalar_atom(which, index, Some(stored));
            self.sync_cached_scalar_atom(py, which, index)?;
        }
        self.columns = pyo3::sync::PyOnceLock::new();
        self.note_mutated();
        Ok(())
    }

    fn write_scalar_atom(&mut self, which: ScalarSection, index: usize, value: Option<f64>) {
        let atom = &mut self.store_mut().atom_data[index];
        match which {
            ScalarSection::Energy => atom.set_energy(value),
            ScalarSection::Charge => atom.set_charge(value),
            ScalarSection::Spin => atom.set_spin(value),
        }
    }

    fn set_symbol_at(&mut self, py: Python<'_>, index: usize, symbol: String) -> PyResult<()> {
        self.ensure_index(index)?;
        let mut snaps = self.snapshot_atoms(py)?;
        snaps[index].symbol = symbol;
        self.replace_atoms(py, snaps)
    }

    fn set_fixed_at(&mut self, py: Python<'_>, index: usize, fixed: [bool; 3]) -> PyResult<()> {
        self.ensure_index(index)?;
        self.store_mut().atom_data[index].set_fixed(fixed);
        self.update_cached_atom(py, index, |atom| atom.fixed = fixed)?;
        self.note_mutated();
        Ok(())
    }

    fn set_atom_id_at(&mut self, py: Python<'_>, index: usize, atom_id: u64) -> PyResult<()> {
        self.ensure_index(index)?;
        let n = self.n_atoms();
        let frame = self.store_mut();
        if frame.atom_ids.len() != n {
            let mut ids = ndarray::Array1::<u64>::zeros(n);
            for i in 0..n {
                ids[i] = frame.atom_data[i].atom_id;
            }
            frame.atom_ids = ids.into_shared();
        }
        frame.atom_ids[index] = atom_id;
        frame.atom_data[index].atom_id = atom_id;
        self.update_cached_atom(py, index, |atom| atom.atom_id = atom_id)?;
        self.columns = pyo3::sync::PyOnceLock::new();
        self.note_mutated();
        Ok(())
    }

    fn set_mass_at(&mut self, py: Python<'_>, index: usize, mass: Option<f64>) -> PyResult<()> {
        self.ensure_index(index)?;
        let n = self.n_atoms();
        let dt = self.dtypes();
        let frame = self.store_mut();
        if frame.masses.len() != n {
            let existing: Vec<f64> = (0..n).map(|i| mass_at(frame, i)).collect();
            frame.masses = FloatArray1::zeros(dt.masses, n);
            for (i, m) in existing.into_iter().enumerate() {
                frame.masses.set_f64(i, m);
            }
        }
        let stored = set_scalar_value(&mut frame.masses, n, index, mass.unwrap_or(0.0), dt.masses);
        self.update_cached_atom(py, index, |atom| atom.mass = Some(stored))?;
        self.columns = pyo3::sync::PyOnceLock::new();
        self.note_mutated();
        Ok(())
    }

    fn section_present_vec(&self, arr: &FloatArray2) -> bool {
        let n = self.n_atoms();
        n > 0 && arr.nrows() == n
    }

    fn section_present_scalar(&self, arr: &FloatArray1) -> bool {
        let n = self.n_atoms();
        n > 0 && arr.len() == n
    }

    fn picked_snaps(&self, py: Python<'_>, indices: &PySliceIndices) -> PyResult<Vec<AtomSnap>> {
        let all = self.snapshot_atoms(py)?;
        let mut picked = Vec::with_capacity(indices.slicelength);
        let mut i = indices.start;
        for _ in 0..indices.slicelength {
            picked.push(all[i as usize].clone());
            i += indices.step;
        }
        Ok(picked)
    }

    fn set_slice_snaps(
        &mut self,
        py: Python<'_>,
        slice: &Bound<'_, PySlice>,
        mut incoming: Vec<(AtomSnap, Option<usize>)>,
    ) -> PyResult<()> {
        let indices = slice_indices(slice, self.n_atoms())?;
        if indices.step != 1 && incoming.len() != indices.slicelength {
            return Err(PyValueError::new_err(format!(
                "attempt to assign sequence of size {} to extended slice of size {}",
                incoming.len(),
                indices.slicelength
            )));
        }
        let mut snaps = self.snapshot_atoms(py)?;
        if indices.step == 1 {
            let start = indices.start as usize;
            for (k, (snap, origin)) in incoming.iter_mut().enumerate() {
                if k < indices.slicelength {
                    carry_own_slot(snap, *origin, start + k);
                }
            }
            let end = start + indices.slicelength;
            let snaps_only = incoming
                .into_iter()
                .map(|(snap, _)| snap)
                .collect::<Vec<_>>();
            snaps.splice(start..end, snaps_only);
        } else {
            let mut i = indices.start;
            for (mut snap, origin) in incoming {
                let dest = i as usize;
                carry_own_slot(&mut snap, origin, dest);
                snaps[dest] = snap;
                i += indices.step;
            }
        }
        self.replace_atoms(py, snaps)
    }

    fn del_at(&mut self, py: Python<'_>, index: usize) -> PyResult<()> {
        self.ensure_index(index)?;
        let mut snaps = self.snapshot_atoms(py)?;
        snaps.remove(index);
        self.replace_atoms(py, snaps)
    }

    fn del_slice(&mut self, py: Python<'_>, slice: &Bound<'_, PySlice>) -> PyResult<()> {
        let indices = slice_indices(slice, self.n_atoms())?;
        let mut drop_at = Vec::with_capacity(indices.slicelength);
        let mut i = indices.start;
        for _ in 0..indices.slicelength {
            drop_at.push(i as usize);
            i += indices.step;
        }
        drop_at.sort_unstable();
        drop_at.dedup();
        let mut snaps = self.snapshot_atoms(py)?;
        for idx in drop_at.into_iter().rev() {
            snaps.remove(idx);
        }
        self.replace_atoms(py, snaps)
    }

    fn same_physical(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        if self.cell != other.cell || self.angles != other.angles {
            return Ok(false);
        }
        let a = self.snapshot_atoms(py)?;
        // A held `Atom` can change between two reads of one frame.
        let b = if std::ptr::eq(self, other) {
            a.clone()
        } else {
            other.snapshot_atoms(py)?
        };
        Ok(a.len() == b.len()
            && a.iter()
                .zip(b.iter())
                .all(|(x, y)| same_physical_atom(x, y)))
    }
}

fn vec_kind(which: VecSection, dt: &StorageDtypes) -> crate::storage_dtype::ElementKind {
    match which {
        VecSection::Velocity => dt.velocities,
        VecSection::Force | VecSection::Magmom | VecSection::Displacement | VecSection::Spread => {
            dt.forces
        }
    }
}

fn vec_array(frame: &ConFrame, which: VecSection) -> &FloatArray2 {
    match which {
        VecSection::Velocity => &frame.velocities,
        VecSection::Force => &frame.forces,
        VecSection::Magmom => &frame.magmoms,
        VecSection::Displacement => &frame.displacements,
        VecSection::Spread => &frame.spreads,
    }
}

fn vec_array_mut(frame: &mut ConFrame, which: VecSection) -> &mut FloatArray2 {
    match which {
        VecSection::Velocity => &mut frame.velocities,
        VecSection::Force => &mut frame.forces,
        VecSection::Magmom => &mut frame.magmoms,
        VecSection::Displacement => &mut frame.displacements,
        VecSection::Spread => &mut frame.spreads,
    }
}

fn scalar_array(frame: &ConFrame, which: ScalarSection) -> &FloatArray1 {
    match which {
        ScalarSection::Energy => &frame.atom_energies,
        ScalarSection::Charge => &frame.charges,
        ScalarSection::Spin => &frame.spins,
    }
}

fn scalar_array_mut(frame: &mut ConFrame, which: ScalarSection) -> &mut FloatArray1 {
    match which {
        ScalarSection::Energy => &mut frame.atom_energies,
        ScalarSection::Charge => &mut frame.charges,
        ScalarSection::Spin => &mut frame.spins,
    }
}

#[derive(Clone, Copy)]
enum VecSection {
    Velocity,
    Force,
    Magmom,
    Displacement,
    Spread,
}

#[derive(Clone, Copy)]
enum ScalarSection {
    Energy,
    Charge,
    Spin,
}

fn datum_vec_axis(atom: &PyAtomDatum, which: VecSection, axis: usize) -> Option<f64> {
    let row = match which {
        VecSection::Velocity => atom.has_velocity().then(|| {
            [
                atom.vx.unwrap_or(0.0),
                atom.vy.unwrap_or(0.0),
                atom.vz.unwrap_or(0.0),
            ]
        }),
        VecSection::Force => atom.has_forces().then(|| {
            [
                atom.fx.unwrap_or(0.0),
                atom.fy.unwrap_or(0.0),
                atom.fz.unwrap_or(0.0),
            ]
        }),
        VecSection::Magmom => {
            (atom.mx.is_some() && atom.my.is_some() && atom.mz.is_some()).then(|| {
                [
                    atom.mx.unwrap_or(0.0),
                    atom.my.unwrap_or(0.0),
                    atom.mz.unwrap_or(0.0),
                ]
            })
        }
        VecSection::Displacement => atom.has_displacement().then(|| {
            [
                atom.dx.unwrap_or(0.0),
                atom.dy.unwrap_or(0.0),
                atom.dz.unwrap_or(0.0),
            ]
        }),
        VecSection::Spread => atom.has_spread().then(|| {
            [
                atom.sx.unwrap_or(0.0),
                atom.sy.unwrap_or(0.0),
                atom.sz.unwrap_or(0.0),
            ]
        }),
    };
    row.map(|values| values[axis])
}

fn datum_scalar(atom: &PyAtomDatum, which: ScalarSection) -> Option<f64> {
    match which {
        ScalarSection::Energy => atom.energy,
        ScalarSection::Charge => atom.charge,
        ScalarSection::Spin => atom.spin,
    }
}

fn store_vec_row(frame: &ConFrame, index: usize, which: VecSection) -> Option<[f64; 3]> {
    let n = frame.atom_data.len();
    let atom = &frame.atom_data[index];
    match which {
        VecSection::Velocity => row_opt(&frame.velocities, index, n).or_else(|| atom.velocity()),
        VecSection::Force => row_opt(&frame.forces, index, n).or_else(|| atom.force()),
        VecSection::Magmom => row_opt(&frame.magmoms, index, n).or_else(|| atom.magmom()),
        VecSection::Displacement => {
            row_opt(&frame.displacements, index, n).or_else(|| atom.displacement())
        }
        VecSection::Spread => row_opt(&frame.spreads, index, n).or_else(|| atom.spread()),
    }
}

fn store_scalar_at(frame: &ConFrame, index: usize, which: ScalarSection) -> Option<f64> {
    let n = frame.atom_data.len();
    let atom = &frame.atom_data[index];
    match which {
        ScalarSection::Energy => scalar_opt(&frame.atom_energies, index, n, atom.energy()),
        ScalarSection::Charge => scalar_opt(&frame.charges, index, n, atom.charge()),
        ScalarSection::Spin => scalar_opt(&frame.spins, index, n, atom.spin()),
    }
}

impl PyConFrame {
    /// One field of the cached `Atom` when that list is the store.
    ///
    /// A store through `Atom` updates that object and can leave the column
    /// at the value from construction. The column is the answer only when
    /// the atom list is not the store. A borrow that cannot start is an
    /// error. It is not a reason to return the older column.
    fn with_cached_atom<T>(
        &self,
        py: Python<'_>,
        index: usize,
        body: impl FnOnce(&PyAtomDatum) -> T,
    ) -> PyResult<Option<T>> {
        if !self.atoms_ready.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(None);
        }
        let Ok(item) = self.atoms.bind(py).get_item(index) else {
            return Ok(None);
        };
        let Ok(atom) = item.cast::<PyAtomDatum>() else {
            return Ok(None);
        };
        Ok(Some(with_atom(atom, body)?))
    }

    fn store_coord_row(&self, py: Python<'_>, index: usize) -> [f64; 3] {
        let n = self.n_atoms();
        let frame = self.store();
        if n > 0 && frame.positions.nrows() == n {
            return frame.positions.as_f64_row(index);
        }
        self.live_xyz(py, index)
    }

    fn field_symbol(&self, py: Python<'_>, index: usize) -> PyResult<String> {
        self.ensure_index(index)?;
        if let Some(symbol) = self.with_cached_atom(py, index, |atom| atom.symbol.clone())? {
            return Ok(symbol);
        }
        Ok(self.store().atom_data[index].symbol.to_string())
    }

    fn field_coord(&self, py: Python<'_>, index: usize, axis: usize) -> PyResult<f64> {
        self.ensure_index(index)?;
        if let Some(value) = self.with_cached_atom(py, index, |atom| atom.read_coord(axis))? {
            return Ok(value);
        }
        Ok(self.store_coord_row(py, index)[axis])
    }

    fn field_fixed(&self, py: Python<'_>, index: usize) -> PyResult<[bool; 3]> {
        self.ensure_index(index)?;
        if let Some(fixed) = self.with_cached_atom(py, index, |atom| atom.fixed)? {
            return Ok(fixed);
        }
        Ok(self.store().atom_data[index].fixed())
    }

    fn field_atom_id(&self, py: Python<'_>, index: usize) -> PyResult<u64> {
        self.ensure_index(index)?;
        if let Some(atom_id) = self.with_cached_atom(py, index, |atom| atom.atom_id)? {
            return Ok(atom_id);
        }
        let frame = self.store();
        let n = frame.atom_data.len();
        if frame.atom_ids.len() == n {
            Ok(frame.atom_ids[index])
        } else {
            Ok(frame.atom_data[index].atom_id)
        }
    }

    fn field_mass(&self, py: Python<'_>, index: usize) -> PyResult<f64> {
        self.ensure_index(index)?;
        if let Some(mass) = self.with_cached_atom(py, index, |atom| atom.mass.unwrap_or(0.0))? {
            return Ok(mass);
        }
        Ok(mass_at(self.store(), index))
    }

    fn field_vec(
        &self,
        py: Python<'_>,
        index: usize,
        which: VecSection,
        axis: usize,
    ) -> PyResult<Option<f64>> {
        self.ensure_index(index)?;
        if let Some(value) =
            self.with_cached_atom(py, index, |atom| datum_vec_axis(atom, which, axis))?
        {
            return Ok(value);
        }
        Ok(store_vec_row(self.store(), index, which).map(|row| row[axis]))
    }

    fn field_scalar(
        &self,
        py: Python<'_>,
        index: usize,
        which: ScalarSection,
    ) -> PyResult<Option<f64>> {
        self.ensure_index(index)?;
        if let Some(value) = self.with_cached_atom(py, index, |atom| datum_scalar(atom, which))? {
            return Ok(value);
        }
        Ok(store_scalar_at(self.store(), index, which))
    }
}

/// Proxy for one atom. Reads and writes go through the owning frame's columns.
#[pyclass(name = "AtomView", frozen)]
struct PyAtomView {
    frame: Py<PyConFrame>,
    index: usize,
}

impl PyAtomView {
    fn snapshot(&self, py: Python<'_>) -> PyResult<AtomSnap> {
        count_atom_view_snapshot();
        shared(self.frame.bind(py))?.snap_at_checked(py, self.index)
    }

    fn frame_field<T>(
        &self,
        py: Python<'_>,
        body: impl FnOnce(&PyConFrame) -> PyResult<T>,
    ) -> PyResult<T> {
        let frame = shared(self.frame.bind(py))?;
        body(&frame)
    }
}

impl PyConFrame {
    fn snap_at_checked(&self, py: Python<'_>, index: usize) -> PyResult<AtomSnap> {
        self.ensure_index(index)?;
        Ok(self.snap_unchecked(py, index))
    }
}

#[pymethods]
impl PyAtomView {
    #[getter]
    fn symbol(&self, py: Python<'_>) -> PyResult<String> {
        self.frame_field(py, |frame| frame.field_symbol(py, self.index))
    }

    #[setter]
    fn set_symbol(&self, py: Python<'_>, symbol: String) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_symbol_at(py, self.index, symbol)
    }

    #[getter]
    fn x(&self, py: Python<'_>) -> PyResult<f64> {
        self.frame_field(py, |frame| frame.field_coord(py, self.index, 0))
    }

    #[setter]
    fn set_x(&self, py: Python<'_>, value: f64) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_position_axis(py, self.index, 0, value)
    }

    #[getter]
    fn y(&self, py: Python<'_>) -> PyResult<f64> {
        self.frame_field(py, |frame| frame.field_coord(py, self.index, 1))
    }

    #[setter]
    fn set_y(&self, py: Python<'_>, value: f64) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_position_axis(py, self.index, 1, value)
    }

    #[getter]
    fn z(&self, py: Python<'_>) -> PyResult<f64> {
        self.frame_field(py, |frame| frame.field_coord(py, self.index, 2))
    }

    #[setter]
    fn set_z(&self, py: Python<'_>, value: f64) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_position_axis(py, self.index, 2, value)
    }

    #[getter]
    fn fixed(&self, py: Python<'_>) -> PyResult<[bool; 3]> {
        self.frame_field(py, |frame| frame.field_fixed(py, self.index))
    }

    #[setter]
    fn set_fixed(&self, py: Python<'_>, fixed: [bool; 3]) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_fixed_at(py, self.index, fixed)
    }

    #[getter]
    fn is_fixed(&self, py: Python<'_>) -> PyResult<bool> {
        let fixed = self.frame_field(py, |frame| frame.field_fixed(py, self.index))?;
        Ok(fixed[0] || fixed[1] || fixed[2])
    }

    #[getter]
    fn atom_id(&self, py: Python<'_>) -> PyResult<u64> {
        self.frame_field(py, |frame| frame.field_atom_id(py, self.index))
    }

    #[setter]
    fn set_atom_id(&self, py: Python<'_>, atom_id: u64) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_atom_id_at(py, self.index, atom_id)
    }

    #[getter]
    fn mass(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        Ok(Some(self.frame_field(py, |frame| {
            frame.field_mass(py, self.index)
        })?))
    }

    #[setter]
    fn set_mass(&self, py: Python<'_>, mass: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_mass_at(py, self.index, mass)
    }

    #[getter]
    fn vx(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Velocity, 0)
        })
    }

    #[setter]
    fn set_vx(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Velocity, self.index, 0, value)
    }

    #[getter]
    fn vy(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Velocity, 1)
        })
    }

    #[setter]
    fn set_vy(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Velocity, self.index, 1, value)
    }

    #[getter]
    fn vz(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Velocity, 2)
        })
    }

    #[setter]
    fn set_vz(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Velocity, self.index, 2, value)
    }

    #[getter]
    fn has_velocity(&self, py: Python<'_>) -> PyResult<bool> {
        let frame = shared(self.frame.bind(py))?;
        Ok(frame.section_present_vec(&frame.store().velocities))
    }

    #[getter]
    fn fx(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Force, 0)
        })
    }

    #[setter]
    fn set_fx(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Force, self.index, 0, value)
    }

    #[getter]
    fn fy(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Force, 1)
        })
    }

    #[setter]
    fn set_fy(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Force, self.index, 1, value)
    }

    #[getter]
    fn fz(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Force, 2)
        })
    }

    #[setter]
    fn set_fz(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Force, self.index, 2, value)
    }

    #[getter]
    fn has_forces(&self, py: Python<'_>) -> PyResult<bool> {
        let frame = shared(self.frame.bind(py))?;
        Ok(frame.section_present_vec(&frame.store().forces))
    }

    #[getter]
    fn energy(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_scalar(py, self.index, ScalarSection::Energy)
        })
    }

    #[setter]
    fn set_energy(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_scalar_axis(
            py,
            ScalarSection::Energy,
            self.index,
            value,
        )
    }

    #[getter]
    fn has_energy(&self, py: Python<'_>) -> PyResult<bool> {
        let frame = shared(self.frame.bind(py))?;
        Ok(frame.section_present_scalar(&frame.store().atom_energies))
    }

    #[getter]
    fn charge(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_scalar(py, self.index, ScalarSection::Charge)
        })
    }

    #[setter]
    fn set_charge(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_scalar_axis(
            py,
            ScalarSection::Charge,
            self.index,
            value,
        )
    }

    #[getter]
    fn spin(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_scalar(py, self.index, ScalarSection::Spin)
        })
    }

    #[setter]
    fn set_spin(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_scalar_axis(py, ScalarSection::Spin, self.index, value)
    }

    #[getter]
    fn mx(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Magmom, 0)
        })
    }
    #[setter]
    fn set_mx(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Magmom, self.index, 0, value)
    }
    #[getter]
    fn my(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Magmom, 1)
        })
    }
    #[setter]
    fn set_my(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Magmom, self.index, 1, value)
    }
    #[getter]
    fn mz(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Magmom, 2)
        })
    }
    #[setter]
    fn set_mz(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Magmom, self.index, 2, value)
    }

    #[getter]
    fn dx(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Displacement, 0)
        })
    }
    #[setter]
    fn set_dx(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(
            py,
            VecSection::Displacement,
            self.index,
            0,
            value,
        )
    }
    #[getter]
    fn dy(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Displacement, 1)
        })
    }
    #[setter]
    fn set_dy(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(
            py,
            VecSection::Displacement,
            self.index,
            1,
            value,
        )
    }
    #[getter]
    fn dz(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Displacement, 2)
        })
    }
    #[setter]
    fn set_dz(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(
            py,
            VecSection::Displacement,
            self.index,
            2,
            value,
        )
    }

    #[getter]
    fn has_displacement(&self, py: Python<'_>) -> PyResult<bool> {
        let frame = shared(self.frame.bind(py))?;
        Ok(frame.section_present_vec(&frame.store().displacements))
    }

    #[getter]
    fn sx(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Spread, 0)
        })
    }
    #[setter]
    fn set_sx(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Spread, self.index, 0, value)
    }
    #[getter]
    fn sy(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Spread, 1)
        })
    }
    #[setter]
    fn set_sy(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Spread, self.index, 1, value)
    }
    #[getter]
    fn sz(&self, py: Python<'_>) -> PyResult<Option<f64>> {
        self.frame_field(py, |frame| {
            frame.field_vec(py, self.index, VecSection::Spread, 2)
        })
    }
    #[setter]
    fn set_sz(&self, py: Python<'_>, value: Option<f64>) -> PyResult<()> {
        exclusive(self.frame.bind(py))?.set_vec_axis(py, VecSection::Spread, self.index, 2, value)
    }

    #[getter]
    fn has_spread(&self, py: Python<'_>) -> PyResult<bool> {
        let frame = shared(self.frame.bind(py))?;
        Ok(frame.section_present_vec(&frame.store().spreads))
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let index = self.index;
        self.frame_field(py, |frame| {
            Ok(format!(
                "AtomView(symbol='{}', x={}, y={}, z={}, atom_id={}, index={})",
                frame.field_symbol(py, index)?,
                frame.field_coord(py, index, 0)?,
                frame.field_coord(py, index, 1)?,
                frame.field_coord(py, index, 2)?,
                frame.field_atom_id(py, index)?,
                index
            ))
        })
    }
}

/// Iterator of [`PyAtomView`] over a frame, forward or reversed.
#[pyclass(name = "AtomIterator", frozen)]
struct PyAtomIter {
    frame: Py<PyConFrame>,
    index: std::sync::atomic::AtomicIsize,
    step: isize,
}

#[pymethods]
impl PyAtomIter {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Py<PyAtomView>>> {
        let n = shared(self.frame.bind(py))?.n_atoms() as isize;
        // Threads sharing one iterator each take a distinct index.
        let index = self
            .index
            .fetch_add(self.step, std::sync::atomic::Ordering::Relaxed);
        if index < 0 || index >= n {
            return Ok(None);
        }
        Ok(Some(Py::new(
            py,
            PyAtomView {
                frame: self.frame.clone_ref(py),
                index: index as usize,
            },
        )?))
    }
}

/// `frame.atoms`: the `Atom` projection. Mutations update the owning frame.
#[pyclass(name = "AtomSequence", frozen)]
struct PyAtomSeq {
    frame: Py<PyConFrame>,
}

#[pymethods]
impl PyAtomSeq {
    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(shared(self.frame.bind(py))?.atom_count(py))
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyIterator>> {
        shared(self.frame.bind(py))?.ensure_atoms(py)?;
        let atoms = shared(self.frame.bind(py))?.atoms.clone_ref(py);
        atoms.into_bound(py).try_iter()
    }

    fn __reversed__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        shared(self.frame.bind(py))?.ensure_atoms(py)?;
        let atoms = shared(self.frame.bind(py))?.atoms.clone_ref(py);
        Ok(py
            .import("builtins")?
            .call_method1("reversed", (atoms,))?
            .unbind())
    }

    fn __getitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        shared(self.frame.bind(py))?.ensure_atoms(py)?;
        let atoms = shared(self.frame.bind(py))?.atoms.clone_ref(py);
        Ok(atoms
            .bind(py)
            .as_any()
            .call_method1("__getitem__", (key,))?
            .unbind())
    }

    fn __setitem__(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        // Snapshot before borrow_mut so `atoms[i] = atoms[j]` can read a view.
        if let Ok(index) = key.extract::<isize>() {
            let mut snap = snap_from_bound(value)?;
            let cached = shared(self.frame.bind(py))?.cached_atom_index(py, value);
            let mut frame = exclusive(self.frame.bind(py))?;
            let i = frame.normalize_index(index)?;
            // `atoms[i] = atoms[i]` refills that object instead of detaching
            // it. Another slot, or another frame, stays a copy.
            carry_own_slot(&mut snap, cached, i);
            let mut snaps = frame.snapshot_atoms(py)?;
            snaps[i] = snap;
            return frame.replace_atoms(py, snaps);
        }
        if let Ok(slice) = key.cast::<PySlice>() {
            let incoming = snaps_for_assign(&self.frame, py, value)?;
            let mut frame = exclusive(self.frame.bind(py))?;
            return frame.set_slice_snaps(py, slice, incoming);
        }
        Err(PyTypeError::new_err(
            "ConFrame indices must be integers or slices",
        ))
    }

    fn __delitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<()> {
        let mut frame = exclusive(self.frame.bind(py))?;
        sequence_delitem(&mut frame, py, key)
    }

    fn __contains__(&self, py: Python<'_>, item: &Bound<'_, PyAny>) -> PyResult<bool> {
        shared(self.frame.bind(py))?.contains_atom(item)
    }

    /// Append an atom. The stored order is CON type-group order, the same
    /// order `write_con` emits, so a repeated symbol joins that symbol's group.
    fn append(&self, py: Python<'_>, atom: &Bound<'_, PyAny>) -> PyResult<()> {
        let snap = snap_from_bound(atom)?;
        let mut frame = exclusive(self.frame.bind(py))?;
        let mut snaps = frame.snapshot_atoms(py)?;
        snaps.push(snap);
        frame.replace_atoms(py, snaps)
    }

    /// Insert an atom at `index` in the current sequence, then store the
    /// frame in CON type-group order.
    fn insert(&self, py: Python<'_>, index: isize, atom: &Bound<'_, PyAny>) -> PyResult<()> {
        let snap = snap_from_bound(atom)?;
        let mut frame = exclusive(self.frame.bind(py))?;
        let mut snaps = frame.snapshot_atoms(py)?;
        let n = snaps.len() as isize;
        let mut i = if index < 0 { index + n } else { index };
        if i < 0 {
            i = 0;
        }
        if i > n {
            i = n;
        }
        snaps.insert(i as usize, snap);
        frame.replace_atoms(py, snaps)
    }

    fn extend(&self, py: Python<'_>, atoms: &Bound<'_, PyAny>) -> PyResult<()> {
        let extra = snaps_from_iterable(atoms)?;
        let mut frame = exclusive(self.frame.bind(py))?;
        let mut snaps = frame.snapshot_atoms(py)?;
        snaps.extend(extra);
        frame.replace_atoms(py, snaps)
    }

    #[pyo3(signature = (index = -1))]
    fn pop(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        let mut frame = exclusive(self.frame.bind(py))?;
        frame.ensure_atoms(py)?;
        let n = frame.atom_count(py) as isize;
        let i = if index < 0 { index + n } else { index };
        if i < 0 || i >= n {
            return Err(PyIndexError::new_err("ConFrame index out of range"));
        }
        let index = i as usize;
        let popped = frame.atoms.bind(py).get_item(index)?.unbind();
        let mut snaps = frame.snapshot_atoms(py)?;
        snaps.remove(index);
        frame.replace_atoms(py, snaps)?;
        Ok(popped)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "AtomSequence(n={})",
            shared(self.frame.bind(py))?.atom_count(py)
        ))
    }
}

#[cfg(feature = "race-hooks")]
const RACE_READY: u8 = 0;
#[cfg(feature = "race-hooks")]
const RACE_ACTIVE: u8 = 1;
#[cfg(feature = "race-hooks")]
const RACE_CLOSED: u8 = 2;

#[cfg(feature = "race-hooks")]
fn validate_race_atom_spread(atom: &PyAtomDatum) -> PyResult<()> {
    if atom.has_spread() {
        let row = [
            atom.sx.unwrap_or(0.0),
            atom.sy.unwrap_or(0.0),
            atom.sz.unwrap_or(0.0),
        ];
        if !row.iter().all(|v| v.is_finite() && *v >= 0.0) {
            return Err(PyValueError::new_err(
                "spread components must be finite and non-negative",
            ));
        }
    }
    Ok(())
}

#[cfg(feature = "race-hooks")]
fn validate_race_atoms(atoms: &[PyAtomDatum]) -> PyResult<()> {
    let mut seen_ids = std::collections::HashSet::with_capacity(atoms.len());
    let mut species_masses: std::collections::HashMap<&str, f64> = std::collections::HashMap::new();
    for atom in atoms {
        validate_race_atom_spread(atom)?;
        if !seen_ids.insert(atom.atom_id) {
            return Err(PyValueError::new_err(format!(
                "duplicate atom_id {} in race list",
                atom.atom_id
            )));
        }
        let mass = atom.mass.unwrap_or(0.0);
        match species_masses.get(atom.symbol.as_str()) {
            Some(&first) => {
                if (mass - first).abs() > ConFrameBuilder::TYPE_MASS_ABS_TOL {
                    return Err(PyValueError::new_err(format!(
                        "atoms of type {} have inconsistent masses",
                        atom.symbol
                    )));
                }
            }
            None => {
                species_masses.insert(atom.symbol.as_str(), mass);
            }
        }
    }
    Ok(())
}

/// Scoped, validated handle for racing in-place atom-list mutations against
/// concurrent frame readers on free-threaded builds.
///
/// Registered only with the `race-hooks` feature. A release module does
/// not export it.
#[cfg(feature = "race-hooks")]
#[pyclass(name = "_AtomListRace")]
struct PyAtomListRace {
    frame: Py<PyConFrame>,
    state: std::sync::atomic::AtomicU8,
    /// One mutator at a time. Readers take the list critical section only.
    write: std::sync::Mutex<()>,
}

#[cfg(feature = "race-hooks")]
impl PyAtomListRace {
    fn ensure_active(&self) -> PyResult<()> {
        if self.state.load(std::sync::atomic::Ordering::Acquire) != RACE_ACTIVE {
            return Err(pyo3::exceptions::PyRuntimeError::new_err(
                "atom list race handle is not active",
            ));
        }
        Ok(())
    }

    /// Take the writer lock without blocking the interpreter, then confirm
    /// `__exit__` has not already resynced the frame.
    ///
    /// Nothing that can run caller code may happen while the guard is held.
    fn write_guard(&self, py: Python<'_>) -> PyResult<std::sync::MutexGuard<'_, ()>> {
        let guard = self
            .write
            .lock_py_attached(py)
            .unwrap_or_else(|err| err.into_inner());
        self.ensure_active()?;
        Ok(guard)
    }
}

#[cfg(feature = "race-hooks")]
#[pymethods]
impl PyAtomListRace {
    fn __enter__<'py>(slf: Bound<'py, Self>) -> PyResult<Bound<'py, Self>> {
        let py = slf.py();
        {
            let this = slf.borrow();
            this.state
                .compare_exchange(
                    RACE_READY,
                    RACE_ACTIVE,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .map_err(|_| {
                    pyo3::exceptions::PyRuntimeError::new_err(
                        "atom list race handle cannot be re-entered",
                    )
                })?;
            let frame = match this.frame.try_borrow(py) {
                Ok(frame) => frame,
                Err(err) => {
                    this.state
                        .store(RACE_CLOSED, std::sync::atomic::Ordering::Release);
                    return Err(err.into());
                }
            };
            if let Err(err) = frame.ensure_atoms(py) {
                this.state
                    .store(RACE_CLOSED, std::sync::atomic::Ordering::Release);
                return Err(err);
            }
        }
        Ok(slf)
    }

    #[pyo3(signature = (_exc_type=None, _exc_val=None, _exc_tb=None))]
    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: Option<&Bound<'_, PyAny>>,
        _exc_val: Option<&Bound<'_, PyAny>>,
        _exc_tb: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        let _write = self
            .write
            .lock_py_attached(py)
            .unwrap_or_else(|err| err.into_inner());
        let state = self.state.load(std::sync::atomic::Ordering::Acquire);
        if state == RACE_ACTIVE {
            let mut frame = self.frame.try_borrow_mut(py)?;
            let snaps = frame.snapshot_atoms(py)?;
            frame.replace_atoms(py, snaps)?;
            self.state
                .store(RACE_CLOSED, std::sync::atomic::Ordering::Release);
        } else if state == RACE_READY {
            let _ = self.state.compare_exchange(
                RACE_READY,
                RACE_CLOSED,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            );
        }
        Ok(false)
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        self.ensure_active()?;
        Ok(self.frame.try_borrow(py)?.atom_count(py))
    }

    fn replace(&self, py: Python<'_>, atoms: &Bound<'_, PyAny>) -> PyResult<()> {
        self.ensure_active()?;
        let mut datums = Vec::new();
        let fresh = PyList::empty(py);
        for item in atoms.try_iter()? {
            let item = item?;
            let datum = item
                .cast::<PyAtomDatum>()
                .map_err(|_| {
                    PyTypeError::new_err("ConFrame atom cache must hold readcon.Atom objects")
                })?
                .try_borrow()?
                .clone();
            datums.push(datum);
            fresh.append(item)?;
        }
        validate_race_atoms(&datums)?;
        let _write = self.write_guard(py)?;
        let frame = self.frame.try_borrow(py)?;
        let list = frame.atoms.bind(py);
        list.as_any()
            .set_item(PySlice::new(py, 0, isize::MAX, 1), &fresh)?;
        Ok(())
    }

    fn append(&self, py: Python<'_>, atom: &Bound<'_, PyAny>) -> PyResult<()> {
        self.ensure_active()?;
        let datum = atom
            .cast::<PyAtomDatum>()
            .map_err(|_| {
                PyTypeError::new_err("ConFrame atom cache must hold readcon.Atom objects")
            })?
            .try_borrow()?
            .clone();
        validate_race_atom_spread(&datum)?;
        let incoming_mass = datum.mass.unwrap_or(0.0);
        let _write = self.write_guard(py)?;
        let frame = self.frame.try_borrow(py)?;
        for existing in read_atom_list(frame.atoms.bind(py))? {
            if existing.atom_id == datum.atom_id {
                return Err(PyValueError::new_err(format!(
                    "duplicate atom_id {} in race list",
                    datum.atom_id
                )));
            }
            if existing.symbol == datum.symbol {
                let first = existing.mass.unwrap_or(0.0);
                if (incoming_mass - first).abs() > ConFrameBuilder::TYPE_MASS_ABS_TOL {
                    return Err(PyValueError::new_err(format!(
                        "atoms of type {} have inconsistent masses",
                        datum.symbol
                    )));
                }
            }
        }
        frame.atoms.bind(py).append(atom)
    }

    fn pop(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.ensure_active()?;
        let _write = self.write_guard(py)?;
        let frame = self.frame.try_borrow(py)?;
        Ok(frame.atoms.bind(py).as_any().call_method0("pop")?.unbind())
    }
}

/// Run `callback` while this thread holds a borrow of `frame`.
///
/// A list-race edit that overlaps the borrow returns an error. It does
/// not panic. Test helper, registered only with `race-hooks`.
#[cfg(feature = "race-hooks")]
#[pyfunction]
#[pyo3(signature = (frame, callback, exclusive_borrow = false))]
fn _hold_frame_borrow(
    frame: &Bound<'_, PyConFrame>,
    callback: &Bound<'_, PyAny>,
    exclusive_borrow: bool,
) -> PyResult<()> {
    if exclusive_borrow {
        let _guard = exclusive(frame)?;
        callback.call0()?;
    } else {
        let _guard = shared(frame)?;
        callback.call0()?;
    }
    Ok(())
}

/// Put `value` on the materialized atom list without checking its type.
///
/// A later snapshot then reports the list error instead of ignoring it.
/// Test helper, registered only with `race-hooks`.
#[cfg(feature = "race-hooks")]
#[pyfunction]
fn _append_foreign_atom(frame: &Bound<'_, PyConFrame>, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let this = shared(frame)?;
    this.ensure_atoms(frame.py())?;
    this.atoms.bind(frame.py()).append(value)
}

#[cfg(feature = "race-hooks")]
#[pyfunction]
fn _atom_list_race(frame: Py<PyConFrame>) -> PyAtomListRace {
    PyAtomListRace {
        frame,
        state: std::sync::atomic::AtomicU8::new(RACE_READY),
        write: std::sync::Mutex::new(()),
    }
}

impl PyConFrame {
    fn contains_atom(&self, item: &Bound<'_, PyAny>) -> PyResult<bool> {
        let wanted = match snap_from_bound(item) {
            Ok(snap) => snap,
            Err(_) => return Ok(false),
        };
        Ok(self
            .snapshot_atoms(item.py())?
            .iter()
            .any(|snap| same_physical_atom(snap, &wanted)))
    }
}

fn sequence_getitem(
    frame_obj: &Py<PyConFrame>,
    py: Python<'_>,
    key: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    if let Ok(index) = key.extract::<isize>() {
        let i = {
            let frame = shared(frame_obj.bind(py))?;
            frame.ensure_atoms(py)?;
            frame.normalize_index(index)?
        };
        return Ok(Py::new(
            py,
            PyAtomView {
                frame: frame_obj.clone_ref(py),
                index: i,
            },
        )?
        .into_any());
    }
    if let Ok(slice) = key.cast::<PySlice>() {
        let frame = shared(frame_obj.bind(py))?;
        let indices = slice_indices(slice, frame.n_atoms())?;
        let snaps = frame.picked_snaps(py, &indices)?;
        let sliced = frame.assemble_like(py, snaps)?;
        return Ok(Py::new(py, sliced)?.into_any());
    }
    Err(PyTypeError::new_err(
        "ConFrame indices must be integers or slices",
    ))
}

fn sequence_delitem(
    frame: &mut PyConFrame,
    py: Python<'_>,
    key: &Bound<'_, PyAny>,
) -> PyResult<()> {
    if let Ok(index) = key.extract::<isize>() {
        let i = frame.normalize_index(index)?;
        return frame.del_at(py, i);
    }
    if let Ok(slice) = key.cast::<PySlice>() {
        return frame.del_slice(py, slice);
    }
    Err(PyTypeError::new_err(
        "ConFrame indices must be integers or slices",
    ))
}
