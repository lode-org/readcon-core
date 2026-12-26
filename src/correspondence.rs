//! Pair atoms across frames by column-5 `atom_id`.
//!
//! CON stores atoms in type-grouped order. The id is the index from before
//! that grouping, so a reactant and a product that a writer grouped
//! differently still name the same atom. These helpers are the map, the
//! reorder, the band check, and the minimum-image displacement of the
//! matched pairs.
//!
//! The cell is [`FrameHeader::cell_matrix`] and [`FrameHeader::pbc_effective`].
//! Lengths and angles are not rebuilt. The displacement goes to the closest
//! image over the lattice of the periodic vectors, in a cell of any shape.
//! An open axis is left out of that lattice, so a flat slab is not inverted
//! through its short `c` vector.
//!
//! ```
//! use readcon_core::types::ConFrameBuilder;
//! use readcon_core::{
//!     IdentityCheck, atom_id_permutation, check_atom_id_consistency,
//!     minimum_image_displacements, reorder_like,
//! };
//!
//! fn frame(rows: &[(u64, &str, f64)]) -> readcon_core::types::ConFrame {
//!     let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
//!     for (id, symbol, x) in rows {
//!         builder.add_atom(symbol, *x, 0.0, 0.0, [false; 3], *id, 12.0);
//!     }
//!     builder.build().unwrap()
//! }
//!
//! let reactant = frame(&[(1, "C", 0.0), (2, "O", 1.0)]);
//! let product = frame(&[(2, "O", 1.2), (1, "C", 0.1)]);
//! let perm = atom_id_permutation(&reactant, &product, IdentityCheck::Strict).unwrap();
//! assert_eq!(perm, vec![1, 0]);
//! let ordered = reorder_like(&reactant, &product, IdentityCheck::Strict).unwrap();
//! assert_eq!(ordered.atom_data[0].atom_id, 1);
//! assert_eq!(ordered.atom_data[1].atom_id, 2);
//! check_atom_id_consistency(&[reactant.clone(), product.clone()], IdentityCheck::Strict)
//!     .unwrap();
//! let disp = minimum_image_displacements(&reactant, &product, IdentityCheck::Strict).unwrap();
//! assert_eq!(disp.len(), 2);
//! assert!((disp[0][0] - 0.1).abs() < 1e-12);
//! ```

use crate::storage_dtype::{FloatArray1, FloatArray2};
use crate::types::{Bond, ConFrame, ConFrameBuilder};
use rustc_hash::FxHashMap;

/// How strictly two atoms that share an `atom_id` must agree.
///
/// Symbol mismatches, duplicate ids, and missing or extra ids fail in both
/// modes. [`IdentityCheck::Strict`] also requires the mass and the fixed
/// mask to agree. Masses within [`ConFrameBuilder::TYPE_MASS_ABS_TOL`] agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IdentityCheck {
    /// Symbol, mass, and fixed mask agree.
    #[default]
    Strict,
    /// Symbol agrees. Mass and fixed mask may differ.
    Lenient,
}

/// Why two frames (or a later frame in a sequence) do not correspond.
#[derive(Debug, Clone, PartialEq)]
pub enum CorrespondenceError {
    /// `check_atom_id_consistency` was given no frames.
    EmptySequence,
    /// The same id occurs twice in one frame.
    Duplicate {
        frame_index: usize,
        atom_id: u64,
        /// Index of the second occurrence.
        atom_index: usize,
        first_index: usize,
    },
    /// `atom_id` is in the reference frame and absent from this frame.
    Missing {
        frame_index: usize,
        atom_id: u64,
        /// Index of the atom in the reference frame.
        reference_index: usize,
    },
    /// `atom_id` is in this frame and absent from the reference frame.
    Extra {
        frame_index: usize,
        atom_id: u64,
        atom_index: usize,
    },
    Symbol {
        frame_index: usize,
        atom_id: u64,
        atom_index: usize,
        reference_symbol: String,
        found_symbol: String,
    },
    Mass {
        frame_index: usize,
        atom_id: u64,
        atom_index: usize,
        reference_mass: f64,
        found_mass: f64,
    },
    Fixed {
        frame_index: usize,
        atom_id: u64,
        atom_index: usize,
        reference_fixed: [bool; 3],
        found_fixed: [bool; 3],
    },
    /// Reference cell matrix cannot be inverted.
    SingularCell {
        determinant: f64,
    },
    NonFiniteDelta,
    NonFiniteCoordinate {
        frame_index: usize,
        atom_id: u64,
        atom_index: usize,
    },
    SectionLength {
        section: &'static str,
        rows: usize,
        atoms: usize,
    },
    BondEndpoint {
        index: u32,
        atoms: usize,
    },
    /// A selected atom index is outside the frame.
    AtomIndex {
        index: usize,
        atoms: usize,
    },
    /// The same atom index was selected twice.
    RepeatedIndex {
        index: usize,
        /// Position in the selection of the first occurrence.
        first_position: usize,
        /// Position in the selection of the second occurrence.
        position: usize,
    },
}

impl CorrespondenceError {
    /// Frame that failed. `None` when the failure is not a frame.
    pub fn frame_index(&self) -> Option<usize> {
        match self {
            Self::EmptySequence | Self::SingularCell { .. } | Self::NonFiniteDelta => None,
            Self::Duplicate { frame_index, .. }
            | Self::Missing { frame_index, .. }
            | Self::Extra { frame_index, .. }
            | Self::Symbol { frame_index, .. }
            | Self::Mass { frame_index, .. }
            | Self::Fixed { frame_index, .. }
            | Self::NonFiniteCoordinate { frame_index, .. } => Some(*frame_index),
            Self::SectionLength { .. }
            | Self::BondEndpoint { .. }
            | Self::AtomIndex { .. }
            | Self::RepeatedIndex { .. } => None,
        }
    }

    /// Atom id involved, when the failure names one atom.
    pub fn atom_id(&self) -> Option<u64> {
        match self {
            Self::Duplicate { atom_id, .. }
            | Self::Missing { atom_id, .. }
            | Self::Extra { atom_id, .. }
            | Self::Symbol { atom_id, .. }
            | Self::Mass { atom_id, .. }
            | Self::Fixed { atom_id, .. }
            | Self::NonFiniteCoordinate { atom_id, .. } => Some(*atom_id),
            _ => None,
        }
    }

    /// Storage index of that atom.
    ///
    /// For [`CorrespondenceError::Missing`] this is the index in the
    /// reference frame. Otherwise it is the index in [`Self::frame_index`].
    pub fn atom_index(&self) -> Option<usize> {
        match self {
            Self::Duplicate { atom_index, .. }
            | Self::Extra { atom_index, .. }
            | Self::Symbol { atom_index, .. }
            | Self::Mass { atom_index, .. }
            | Self::Fixed { atom_index, .. }
            | Self::NonFiniteCoordinate { atom_index, .. } => Some(*atom_index),
            Self::Missing {
                reference_index, ..
            } => Some(*reference_index),
            _ => None,
        }
    }
}

impl std::fmt::Display for CorrespondenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptySequence => {
                write!(f, "atom-id consistency check needs at least one frame")
            }
            Self::Duplicate {
                frame_index,
                atom_id,
                atom_index,
                first_index,
            } => write!(
                f,
                "duplicate atom_id {atom_id} in frame {frame_index} at index {atom_index} (first index {first_index})"
            ),
            Self::Missing {
                frame_index,
                atom_id,
                reference_index,
            } => write!(
                f,
                "frame {frame_index} is missing atom_id {atom_id} (reference index {reference_index})"
            ),
            Self::Extra {
                frame_index,
                atom_id,
                atom_index,
            } => write!(
                f,
                "frame {frame_index} atom_id {atom_id} at index {atom_index} is not in the reference frame"
            ),
            Self::Symbol {
                frame_index,
                atom_id,
                atom_index,
                reference_symbol,
                found_symbol,
            } => write!(
                f,
                "frame {frame_index} atom_id {atom_id} at index {atom_index} has symbol {found_symbol}; reference symbol is {reference_symbol}"
            ),
            Self::Mass {
                frame_index,
                atom_id,
                atom_index,
                reference_mass,
                found_mass,
            } => write!(
                f,
                "frame {frame_index} atom_id {atom_id} at index {atom_index} has mass {found_mass}; reference mass is {reference_mass} (tolerance {})",
                ConFrameBuilder::TYPE_MASS_ABS_TOL
            ),
            Self::Fixed {
                frame_index,
                atom_id,
                atom_index,
                reference_fixed,
                found_fixed,
            } => write!(
                f,
                "frame {frame_index} atom_id {atom_id} at index {atom_index} has fixed mask {found_fixed:?}; reference fixed mask is {reference_fixed:?}"
            ),
            Self::SingularCell { determinant } => write!(
                f,
                "minimum-image displacement: the periodic cell is singular (cell-matrix or Gram determinant {determinant})"
            ),
            Self::NonFiniteDelta => {
                write!(
                    f,
                    "minimum-image displacement: cartesian delta is non-finite"
                )
            }
            Self::NonFiniteCoordinate {
                frame_index,
                atom_id,
                atom_index,
            } => write!(
                f,
                "frame {frame_index} atom_id {atom_id} at index {atom_index} has a non-finite coordinate"
            ),
            Self::SectionLength {
                section,
                rows,
                atoms,
            } => write!(f, "{section} has {rows} rows for {atoms} atoms"),
            Self::BondEndpoint { index, atoms } => {
                write!(
                    f,
                    "bond endpoint {index} is outside the atom list ({atoms} atoms)"
                )
            }
            Self::AtomIndex { index, atoms } => {
                write!(f, "atom index {index} is outside the frame ({atoms} atoms)")
            }
            Self::RepeatedIndex {
                index,
                first_position,
                position,
            } => write!(
                f,
                "atom index {index} is selected twice (positions {first_position} and {position})"
            ),
        }
    }
}

impl std::error::Error for CorrespondenceError {}

/// `perm[i]` is the index in `other` of the atom whose `atom_id` equals
/// `reference.atom_data[i].atom_id`.
///
/// Frame index 0 in an error is `reference`. Frame index 1 is `other`.
pub fn atom_id_permutation(
    reference: &ConFrame,
    other: &ConFrame,
    check: IdentityCheck,
) -> Result<Vec<usize>, CorrespondenceError> {
    atom_id_permutation_at(reference, other, 1, check)
}

fn atom_id_permutation_at(
    reference: &ConFrame,
    other: &ConFrame,
    other_index: usize,
    check: IdentityCheck,
) -> Result<Vec<usize>, CorrespondenceError> {
    index_ids(&reference.atom_data, 0)?;
    let other_index_map = index_ids(&other.atom_data, other_index)?;
    let ref_mass = masses_of(reference)?;
    let other_mass = masses_of(other)?;
    let mut perm = Vec::with_capacity(reference.atom_data.len());
    for (ri, atom) in reference.atom_data.iter().enumerate() {
        let Some(&bi) = other_index_map.get(&atom.atom_id) else {
            return Err(CorrespondenceError::Missing {
                frame_index: other_index,
                atom_id: atom.atom_id,
                reference_index: ri,
            });
        };
        let found = &other.atom_data[bi];
        if found.symbol != atom.symbol {
            return Err(CorrespondenceError::Symbol {
                frame_index: other_index,
                atom_id: atom.atom_id,
                atom_index: bi,
                reference_symbol: atom.symbol.to_string(),
                found_symbol: found.symbol.to_string(),
            });
        }
        if check == IdentityCheck::Strict {
            let reference_mass = ref_mass[ri];
            let found_mass = other_mass[bi];
            if !reference_mass.is_finite()
                || !found_mass.is_finite()
                || (reference_mass - found_mass).abs() > ConFrameBuilder::TYPE_MASS_ABS_TOL
            {
                return Err(CorrespondenceError::Mass {
                    frame_index: other_index,
                    atom_id: atom.atom_id,
                    atom_index: bi,
                    reference_mass,
                    found_mass,
                });
            }
            if found.fixed() != atom.fixed() {
                return Err(CorrespondenceError::Fixed {
                    frame_index: other_index,
                    atom_id: atom.atom_id,
                    atom_index: bi,
                    reference_fixed: atom.fixed(),
                    found_fixed: found.fixed(),
                });
            }
        }
        perm.push(bi);
    }
    if other.atom_data.len() != reference.atom_data.len() {
        let mut seen = vec![false; other.atom_data.len()];
        for &bi in &perm {
            seen[bi] = true;
        }
        for (i, atom) in other.atom_data.iter().enumerate() {
            if !seen[i] {
                return Err(CorrespondenceError::Extra {
                    frame_index: other_index,
                    atom_id: atom.atom_id,
                    atom_index: i,
                });
            }
        }
    }
    Ok(perm)
}

fn index_ids(
    atoms: &[crate::types::AtomDatum],
    frame_index: usize,
) -> Result<FxHashMap<u64, usize>, CorrespondenceError> {
    let mut map = FxHashMap::with_capacity_and_hasher(atoms.len(), Default::default());
    for (i, atom) in atoms.iter().enumerate() {
        if let Some(first) = map.insert(atom.atom_id, i) {
            return Err(CorrespondenceError::Duplicate {
                frame_index,
                atom_id: atom.atom_id,
                atom_index: i,
                first_index: first,
            });
        }
    }
    Ok(map)
}

fn masses_of(frame: &ConFrame) -> Result<Vec<f64>, CorrespondenceError> {
    let n = frame.atom_data.len();
    if frame.masses.len() != n {
        return Err(CorrespondenceError::SectionLength {
            section: "masses",
            rows: frame.masses.len(),
            atoms: n,
        });
    }
    Ok((0..n).map(|i| frame.masses.get_f64(i)).collect())
}

/// `other` with atoms stored in `reference` order.
///
/// Positions, velocities, forces, and the other per-atom sections move
/// with the atom. Bond endpoints, which are `atom_data` indices, are
/// remapped. The cell, the metadata, and the per-frame scalars stay
/// those of `other`. Type counts are rebuilt from the new order so the
/// frame still writes as CON when that order is type-grouped.
pub fn reorder_like(
    reference: &ConFrame,
    other: &ConFrame,
    check: IdentityCheck,
) -> Result<ConFrame, CorrespondenceError> {
    let perm = atom_id_permutation(reference, other, check)?;
    apply_permutation(other, &perm)
}

fn apply_permutation(frame: &ConFrame, perm: &[usize]) -> Result<ConFrame, CorrespondenceError> {
    let n = perm.len();
    let mut atoms = Vec::with_capacity(n);
    for &j in perm {
        let mut atom = frame.atom_data[j].clone();
        overlay_sections(&mut atom, frame, j)?;
        atoms.push(atom);
    }
    let velocities = permute_rows(&frame.velocities, perm, "velocities")?;
    let forces = permute_rows(&frame.forces, perm, "forces")?;
    let mut out = frame.clone();
    // The clone's atoms address its velocity and force columns. Both are
    // replaced here, and the atoms in `perm` order then address the rows
    // of the permuted columns.
    let bound = out.materialise_section_slots();
    out.atom_data = atoms;
    out.positions = permute_rows(&frame.positions, perm, "positions")?;
    out.velocities = velocities.into();
    out.forces = forces.into();
    out.magmoms = permute_rows(&frame.magmoms, perm, "magmoms")?.into();
    out.displacements = permute_rows(&frame.displacements, perm, "displacements")?.into();
    out.spreads = permute_rows(&frame.spreads, perm, "spreads")?.into();
    out.atom_energies = permute_col(&frame.atom_energies, perm, "energies")?.into();
    out.charges = permute_col(&frame.charges, perm, "charges")?.into();
    out.spins = permute_col(&frame.spins, perm, "spins")?.into();
    out.masses = permute_col(&frame.masses, perm, "masses")?;
    let ids: Vec<u64> = perm.iter().map(|&j| frame.atom_data[j].atom_id).collect();
    out.atom_ids = ndarray::Array1::from_vec(ids).into_shared();
    refresh_type_runs(&mut out);
    remap_bonds(&mut out, perm)?;
    if !bound.is_empty() {
        let bound: Vec<bool> = perm.iter().map(|&j| bound[j]).collect();
        out.bind_section_slots(&bound);
    }
    Ok(out)
}

fn position_of(frame: &ConFrame, i: usize) -> Result<[f64; 3], CorrespondenceError> {
    let n = frame.atom_data.len();
    if frame.positions.nrows() == n {
        return Ok(frame.positions.as_f64_row(i));
    }
    Err(CorrespondenceError::SectionLength {
        section: "positions",
        rows: frame.positions.nrows(),
        atoms: n,
    })
}

fn overlay_sections(
    atom: &mut crate::types::AtomDatum,
    frame: &ConFrame,
    j: usize,
) -> Result<(), CorrespondenceError> {
    let n = frame.atom_data.len();
    if frame.velocities.nrows() == n {
        atom.set_velocity(Some(frame.velocities.as_f64_row(j)));
    } else if frame.velocities.nrows() != 0 {
        return Err(CorrespondenceError::SectionLength {
            section: "velocities",
            rows: frame.velocities.nrows(),
            atoms: n,
        });
    }
    if frame.forces.nrows() == n {
        atom.set_force(Some(frame.forces.as_f64_row(j)));
    } else if frame.forces.nrows() != 0 {
        return Err(CorrespondenceError::SectionLength {
            section: "forces",
            rows: frame.forces.nrows(),
            atoms: n,
        });
    }
    if frame.atom_energies.len() == n {
        atom.set_energy(Some(frame.atom_energies.get_f64(j)));
    } else if !frame.atom_energies.is_empty() {
        return Err(CorrespondenceError::SectionLength {
            section: "energies",
            rows: frame.atom_energies.len(),
            atoms: n,
        });
    }
    if frame.charges.len() == n {
        atom.set_charge(Some(frame.charges.get_f64(j)));
    } else if !frame.charges.is_empty() {
        return Err(CorrespondenceError::SectionLength {
            section: "charges",
            rows: frame.charges.len(),
            atoms: n,
        });
    }
    if frame.spins.len() == n {
        atom.set_spin(Some(frame.spins.get_f64(j)));
    } else if !frame.spins.is_empty() {
        return Err(CorrespondenceError::SectionLength {
            section: "spins",
            rows: frame.spins.len(),
            atoms: n,
        });
    }
    if frame.magmoms.nrows() == n {
        atom.set_magmom(Some(frame.magmoms.as_f64_row(j)));
    } else if frame.magmoms.nrows() != 0 {
        return Err(CorrespondenceError::SectionLength {
            section: "magmoms",
            rows: frame.magmoms.nrows(),
            atoms: n,
        });
    }
    if frame.displacements.nrows() == n {
        atom.set_displacement(Some(frame.displacements.as_f64_row(j)));
    } else if frame.displacements.nrows() != 0 {
        return Err(CorrespondenceError::SectionLength {
            section: "displacements",
            rows: frame.displacements.nrows(),
            atoms: n,
        });
    }
    if frame.spreads.nrows() == n {
        atom.set_spread(Some(frame.spreads.as_f64_row(j)));
    } else if frame.spreads.nrows() != 0 {
        return Err(CorrespondenceError::SectionLength {
            section: "spreads",
            rows: frame.spreads.nrows(),
            atoms: n,
        });
    }
    Ok(())
}

fn permute_rows(
    src: &FloatArray2,
    perm: &[usize],
    section: &'static str,
) -> Result<FloatArray2, CorrespondenceError> {
    let n = perm.len();
    if src.nrows() == 0 {
        return Ok(FloatArray2::zeros(src.kind(), 0, 3));
    }
    if src.nrows() != n {
        return Err(CorrespondenceError::SectionLength {
            section,
            rows: src.nrows(),
            atoms: n,
        });
    }
    let mut out = FloatArray2::zeros(src.kind(), n, src.ncols().max(3));
    for (i, &j) in perm.iter().enumerate() {
        out.set_f64_row(i, src.as_f64_row(j));
    }
    Ok(out)
}

fn permute_col(
    src: &FloatArray1,
    perm: &[usize],
    section: &'static str,
) -> Result<FloatArray1, CorrespondenceError> {
    let n = perm.len();
    if src.is_empty() {
        return Ok(FloatArray1::zeros(src.kind(), 0));
    }
    if src.len() != n {
        return Err(CorrespondenceError::SectionLength {
            section,
            rows: src.len(),
            atoms: n,
        });
    }
    let mut out = FloatArray1::zeros(src.kind(), n);
    for (i, &j) in perm.iter().enumerate() {
        out.set_f64(i, src.get_f64(j));
    }
    Ok(out)
}

fn refresh_type_runs(frame: &mut ConFrame) {
    let n = frame.atom_data.len();
    if n == 0 {
        frame.header.natm_types = 0;
        frame.header.natms_per_type.clear();
        frame.header.masses_per_type.clear();
        return;
    }
    let mut counts = Vec::new();
    let mut masses = Vec::new();
    let mut run_symbol = frame.atom_data[0].symbol.clone();
    let mut run_count = 0usize;
    let mut run_mass = frame.masses.get_f64(0);
    for i in 0..n {
        let mass = frame.masses.get_f64(i);
        if frame.atom_data[i].symbol != run_symbol || ConFrameBuilder::masses_differ(mass, run_mass)
        {
            counts.push(run_count);
            masses.push(run_mass);
            run_symbol = frame.atom_data[i].symbol.clone();
            run_count = 0;
            run_mass = mass;
        }
        run_count += 1;
    }
    counts.push(run_count);
    masses.push(run_mass);
    frame.header.natm_types = counts.len();
    frame.header.natms_per_type = counts;
    frame.header.masses_per_type = masses;
}

fn remap_bonds(frame: &mut ConFrame, perm: &[usize]) -> Result<(), CorrespondenceError> {
    let bonds = frame.bonds();
    if bonds.is_empty() {
        return Ok(());
    }
    let n = perm.len();
    let mut inverse = vec![0usize; n];
    for (i, &j) in perm.iter().enumerate() {
        inverse[j] = i;
    }
    let mut mapped = Vec::with_capacity(bonds.len());
    for bond in bonds {
        if bond.i as usize >= n {
            return Err(CorrespondenceError::BondEndpoint {
                index: bond.i,
                atoms: n,
            });
        }
        if bond.j as usize >= n {
            return Err(CorrespondenceError::BondEndpoint {
                index: bond.j,
                atoms: n,
            });
        }
        mapped.push(Bond {
            i: inverse[bond.i as usize] as u32,
            j: inverse[bond.j as usize] as u32,
            order: bond.order,
        });
    }
    frame.header.set_bonds(&mapped);
    Ok(())
}

/// The atoms of `frame` at `indices`, in that order, as a frame of their own.
///
/// `indices` are `atom_data` indices. Each selected atom keeps its
/// position, symbol, mass, fixed flags and `atom_id`, and its row of every
/// per-atom section the frame carries: velocities, forces, energies,
/// charges, spins, magnetic moments, displacements and spreads. The cell,
/// the header lines, the metadata and the per-frame scalars are those of
/// `frame`. A bond is kept, with its endpoints renumbered, when both of
/// its atoms are selected, and dropped otherwise. Type counts are rebuilt
/// from the new order, so the result writes as CON when that order is
/// type-grouped.
///
/// The ids are what ties the sub-frame back to its source: an atom of the
/// result is the atom of `frame` with the same `atom_id`.
///
/// # Errors
///
/// [`CorrespondenceError::AtomIndex`] for an index outside the frame,
/// [`CorrespondenceError::RepeatedIndex`] for an index given twice, and
/// [`CorrespondenceError::SectionLength`] for a per-atom section whose
/// length is neither zero nor the atom count.
pub fn subframe(frame: &ConFrame, indices: &[usize]) -> Result<ConFrame, CorrespondenceError> {
    let n = frame.atom_data.len();
    let mut position_of_index: std::collections::HashMap<usize, usize> =
        std::collections::HashMap::with_capacity(indices.len());
    for (position, &index) in indices.iter().enumerate() {
        if index >= n {
            return Err(CorrespondenceError::AtomIndex { index, atoms: n });
        }
        if let Some(&first_position) = position_of_index.get(&index) {
            return Err(CorrespondenceError::RepeatedIndex {
                index,
                first_position,
                position,
            });
        }
        position_of_index.insert(index, position);
    }
    let mut out = frame.clone();
    let mut atoms = Vec::with_capacity(indices.len());
    for &j in indices {
        let mut atom = frame.atom_data[j].clone();
        overlay_sections(&mut atom, frame, j)?;
        atoms.push(atom);
    }
    out.atom_data = atoms;
    out.positions = select_rows(&frame.positions, indices, n, "positions")?;
    out.velocities = select_rows(&frame.velocities, indices, n, "velocities")?.into();
    out.forces = select_rows(&frame.forces, indices, n, "forces")?.into();
    out.magmoms = select_rows(&frame.magmoms, indices, n, "magmoms")?.into();
    out.displacements = select_rows(&frame.displacements, indices, n, "displacements")?.into();
    out.spreads = select_rows(&frame.spreads, indices, n, "spreads")?.into();
    out.atom_energies = select_col(&frame.atom_energies, indices, n, "energies")?.into();
    out.charges = select_col(&frame.charges, indices, n, "charges")?.into();
    out.spins = select_col(&frame.spins, indices, n, "spins")?.into();
    out.masses = select_col(&frame.masses, indices, n, "masses")?;
    let ids: Vec<u64> = indices
        .iter()
        .map(|&j| frame.atom_data[j].atom_id)
        .collect();
    out.atom_ids = ndarray::Array1::from_vec(ids).into_shared();
    refresh_type_runs(&mut out);
    let kept: Vec<Bond> = frame
        .bonds()
        .into_iter()
        .filter_map(|bond| {
            let i = position_of_index.get(&(bond.i as usize))?;
            let j = position_of_index.get(&(bond.j as usize))?;
            Some(Bond {
                i: *i as u32,
                j: *j as u32,
                order: bond.order,
            })
        })
        .collect();
    if !frame.bonds().is_empty() {
        out.header.set_bonds(&kept);
    }
    Ok(out)
}

fn select_rows(
    src: &FloatArray2,
    indices: &[usize],
    atoms: usize,
    section: &'static str,
) -> Result<FloatArray2, CorrespondenceError> {
    if src.nrows() == 0 {
        return Ok(FloatArray2::zeros(src.kind(), 0, 3));
    }
    if src.nrows() != atoms {
        return Err(CorrespondenceError::SectionLength {
            section,
            rows: src.nrows(),
            atoms,
        });
    }
    let mut out = FloatArray2::zeros(src.kind(), indices.len(), src.ncols().max(3));
    for (i, &j) in indices.iter().enumerate() {
        out.set_f64_row(i, src.as_f64_row(j));
    }
    Ok(out)
}

fn select_col(
    src: &FloatArray1,
    indices: &[usize],
    atoms: usize,
    section: &'static str,
) -> Result<FloatArray1, CorrespondenceError> {
    if src.is_empty() {
        return Ok(FloatArray1::zeros(src.kind(), 0));
    }
    if src.len() != atoms {
        return Err(CorrespondenceError::SectionLength {
            section,
            rows: src.len(),
            atoms,
        });
    }
    let mut out = FloatArray1::zeros(src.kind(), indices.len());
    for (i, &j) in indices.iter().enumerate() {
        out.set_f64(i, src.get_f64(j));
    }
    Ok(out)
}

/// Walk `frames` in order. Frame 0 is the reference.
///
/// The error is the first frame that disagrees with frame 0, and the
/// atom involved. A one-frame sequence checks that its ids are unique.
pub fn check_atom_id_consistency(
    frames: &[ConFrame],
    check: IdentityCheck,
) -> Result<(), CorrespondenceError> {
    let refs: Vec<&ConFrame> = frames.iter().collect();
    check_atom_id_consistency_refs(&refs, check)
}

pub(crate) fn check_atom_id_consistency_refs(
    frames: &[&ConFrame],
    check: IdentityCheck,
) -> Result<(), CorrespondenceError> {
    let Some(reference) = frames.first() else {
        return Err(CorrespondenceError::EmptySequence);
    };
    if frames.len() == 1 {
        index_ids(&reference.atom_data, 0)?;
        return Ok(());
    }
    for (i, frame) in frames.iter().enumerate().skip(1) {
        atom_id_permutation_at(reference, frame, i, check)?;
    }
    Ok(())
}

/// Minimum-image displacement of each reference atom toward the atom in
/// `other` with the same `atom_id`.
///
/// Row `i` is `r_other - r_reference` for reference atom `i`, taken to the
/// periodic image of the atom in `other` that is closest, in a cell of any
/// shape. The cell and the periodic flags are the reference frame's
/// [`FrameHeader::cell_matrix`] and [`FrameHeader::pbc_effective`].
/// [`minimum_image_delta`] states the rule for one difference.
pub fn minimum_image_displacements(
    reference: &ConFrame,
    other: &ConFrame,
    check: IdentityCheck,
) -> Result<Vec<[f64; 3]>, CorrespondenceError> {
    let perm = atom_id_permutation(reference, other, check)?;
    if perm.is_empty() {
        return Ok(Vec::new());
    }
    let images = Images::new(
        reference.header.cell_matrix(),
        reference.header.pbc_effective(),
    )?;
    let mut out = Vec::with_capacity(perm.len());
    for (i, &j) in perm.iter().enumerate() {
        let ra = position_of(reference, i)?;
        let rb = position_of(other, j)?;
        if !finite3(ra) {
            return Err(CorrespondenceError::NonFiniteCoordinate {
                frame_index: 0,
                atom_id: reference.atom_data[i].atom_id,
                atom_index: i,
            });
        }
        if !finite3(rb) {
            return Err(CorrespondenceError::NonFiniteCoordinate {
                frame_index: 1,
                atom_id: other.atom_data[j].atom_id,
                atom_index: j,
            });
        }
        let delta = [rb[0] - ra[0], rb[1] - ra[1], rb[2] - ra[2]];
        out.push(images.shortest(delta)?);
    }
    Ok(out)
}

fn finite3(v: [f64; 3]) -> bool {
    v.iter().all(|x| x.is_finite())
}

/// The shortest periodic image of one cartesian delta.
///
/// `cell` is a [`FrameHeader::cell_matrix`]: each row is a lattice vector.
/// The images are `delta` plus every integer combination of the rows that
/// `pbc` marks periodic. The component normal to the periodic rows is left
/// as it is.
///
/// Rounding each fractional coordinate to the nearest integer finds that
/// image only where the periodic rows are perpendicular. In any other cell,
/// such as a hexagonal cell or the primitive cell of a face-centred or
/// body-centred cubic lattice, a neighbouring image can be shorter, and in a
/// strongly slanted cell the shortest one can be many cells away. The
/// periodic rows are therefore reduced to short vectors of the same lattice
/// before the search.
///
/// When two images have the same length, the rounded one is returned if it
/// is one of them. `f64::round` breaks a half-integer away from zero.
///
/// Reducing the cell costs more than wrapping one delta.
/// [`minimum_image_displacements`] reduces it once for all atoms.
///
/// # Errors
///
/// [`CorrespondenceError::NonFiniteDelta`] for a NaN or infinite component
/// of `delta`, and [`CorrespondenceError::SingularCell`] when the periodic
/// rows are not finite and linearly independent.
pub fn minimum_image_delta(
    cell: [[f64; 3]; 3],
    pbc: [bool; 3],
    delta: [f64; 3],
) -> Result<[f64; 3], CorrespondenceError> {
    if !finite3(delta) {
        return Err(CorrespondenceError::NonFiniteDelta);
    }
    // One delta in the common cell needs no prepared lattice.
    if pbc == [true; 3] && perpendicular(cell) {
        return Ok(wrap_rounded(delta, &cell, &cell_inverse(cell)?));
    }
    Images::new(cell, pbc)?.shortest(delta)
}

/// The periodic lattice of one cell, prepared for many deltas.
enum Images {
    Open,
    Wire([f64; 3]),
    Slab([f64; 3], [f64; 3]),
    Full {
        cell: [[f64; 3]; 3],
        inverse: [[f64; 3]; 3],
        /// `None` when the rows are perpendicular, where rounding is exact.
        /// Boxed so that such a cell does not carry the unused space.
        reduced: Option<Box<Superbasis>>,
    },
}

impl Images {
    fn new(cell: [[f64; 3]; 3], pbc: [bool; 3]) -> Result<Self, CorrespondenceError> {
        let mut periodic = (0..3).filter(|&axis| pbc[axis]).map(|axis| cell[axis]);
        Ok(match (periodic.next(), periodic.next(), periodic.next()) {
            (None, ..) => Self::Open,
            (Some(axis), None, _) => Self::Wire(axis),
            (Some(u), Some(v), None) => Self::Slab(u, v),
            _ => {
                let inverse = cell_inverse(cell)?;
                let reduced = if perpendicular(cell) {
                    None
                } else {
                    let singular = CorrespondenceError::SingularCell {
                        determinant: det3(cell),
                    };
                    Some(Box::new(Superbasis::new(cell).ok_or(singular)?))
                };
                Self::Full {
                    cell,
                    inverse,
                    reduced,
                }
            }
        })
    }

    fn shortest(&self, delta: [f64; 3]) -> Result<[f64; 3], CorrespondenceError> {
        if !finite3(delta) {
            return Err(CorrespondenceError::NonFiniteDelta);
        }
        match self {
            Self::Open => Ok(delta),
            Self::Wire(axis) => wrap_wire(delta, *axis),
            Self::Slab(u, v) => wrap_slab(delta, *u, *v),
            Self::Full {
                cell,
                inverse,
                reduced,
            } => {
                let rounded = wrap_rounded(delta, cell, inverse);
                Ok(match reduced {
                    None => rounded,
                    Some(reduced) => reduced.shortest(delta, rounded),
                })
            }
        }
    }
}

/// Subtract the nearest integer from each fraction. `inverse` belongs to
/// `basis`, whose rows are lattice vectors.
fn wrap_rounded(delta: [f64; 3], basis: &[[f64; 3]; 3], inverse: &[[f64; 3]; 3]) -> [f64; 3] {
    let mut frac = mul_row(delta, *inverse);
    for component in &mut frac {
        *component -= round_away(*component);
    }
    mul_row(frac, *basis)
}

/// `f64::round`. That one is a library call per component on a target
/// without a rounding instruction, such as baseline x86-64.
#[inline]
fn round_away(x: f64) -> f64 {
    // The largest double below one half, so that a fraction just under one
    // half does not reach the next integer in the sum.
    const BELOW_HALF: f64 = 0.5 - f64::EPSILON / 4.0;
    if x.abs() < 4_503_599_627_370_496.0 {
        (x + BELOW_HALF.copysign(x)) as i64 as f64
    } else {
        x
    }
}

/// Whether the rows are perpendicular to rounding error.
fn perpendicular(cell: [[f64; 3]; 3]) -> bool {
    [(0, 1), (0, 2), (1, 2)].iter().all(|&(i, j)| {
        let (u, v) = (cell[i], cell[j]);
        dot(u, v).abs() <= 1e-12 * dot(u, u).min(dot(v, v))
    })
}

/// Four short vectors of a lattice that sum to zero, three of which are a
/// basis, with no acute angle between any two of them.
///
/// Every lattice in three dimensions has such a set (Selling 1874; Conway
/// and Sloane 1992, <https://doi.org/10.1098/rspa.1992.0004>). The faces of
/// the lattice's Voronoi cell then belong to the seven vectors in `faces`
/// and their negatives. A vector that none of these shortens lies in that
/// cell, so no other image is shorter.
struct Superbasis {
    basis: [[f64; 3]; 3],
    inverse: [[f64; 3]; 3],
    faces: [[f64; 3]; 7],
    /// A quarter of the squared shortest lattice vector. An image within
    /// half that vector of the origin is the shortest one.
    inside: f64,
}

impl Superbasis {
    /// `None` when the reduction does not finish or its result is singular.
    fn new(cell: [[f64; 3]; 3]) -> Option<Self> {
        let [a, b, c] = pairwise_reduce(cell);
        let mut v = [a, b, c, neg(add(add(a, b), c))];
        let mut steps = 0;
        while let Some((i, j)) = acute_pair(&v) {
            if steps == 1000 {
                return None;
            }
            steps += 1;
            let step = v[i];
            for (k, vector) in v.iter_mut().enumerate() {
                if k != i && k != j {
                    *vector = add(*vector, step);
                }
            }
            v[i] = neg(step);
        }
        let basis = [v[0], v[1], v[2]];
        let (inverse, _) = invert_cell(basis)?;
        let faces = [
            v[0],
            v[1],
            v[2],
            v[3],
            add(v[0], v[1]),
            add(v[0], v[2]),
            add(v[1], v[2]),
        ];
        let shortest = faces
            .iter()
            .map(|face| dot(*face, *face))
            .fold(f64::INFINITY, f64::min);
        Some(Self {
            basis,
            inverse,
            faces,
            inside: 0.25 * shortest,
        })
    }

    /// The shortest image of `delta`. `rounded` is one of its images, and
    /// it is returned unless another is shorter.
    fn shortest(&self, delta: [f64; 3], rounded: [f64; 3]) -> [f64; 3] {
        let rounded_n2 = dot(rounded, rounded);
        if rounded_n2 <= self.inside {
            return rounded;
        }
        let mut best = wrap_rounded(delta, &self.basis, &self.inverse);
        // Each pass shortens the vector, and it starts within a few faces
        // of the end. The bound stops a walk that rounding error drives.
        for _ in 0..64 {
            let mut moved = false;
            for face in self.faces {
                let along = dot(best, face);
                if 2.0 * along.abs() > dot(face, face) * (1.0 + 1e-12) {
                    best = axpy(best, -along.signum(), face);
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        if dot(best, best) * (1.0 + 1e-12) < rounded_n2 {
            best
        } else {
            rounded
        }
    }
}

/// The first pair with an angle below 90 degrees beyond rounding error.
fn acute_pair(v: &[[f64; 3]; 4]) -> Option<(usize, usize)> {
    [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)]
        .into_iter()
        .find(|&(i, j)| dot(v[i], v[j]) > 1e-12 * dot(v[i], v[i]).min(dot(v[j], v[j])))
}

/// Shorten each vector by whole multiples of the shorter ones. A slanted
/// cell becomes compact in a few passes. The lattice stays the same.
fn pairwise_reduce(mut v: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    for _ in 0..128 {
        v.sort_by(|p, q| dot(*p, *p).total_cmp(&dot(*q, *q)));
        let mut changed = false;
        for (i, j) in [(1, 0), (2, 1), (2, 0)] {
            let mu = dot(v[i], v[j]) / dot(v[j], v[j]);
            // At exactly one half the vector would only change its sign
            // along `v[j]`, and the next pass would change it back.
            if mu.abs() > 0.5 + 1e-12 {
                v[i] = axpy(v[i], -mu.round(), v[j]);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    v
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    axpy(a, 1.0, b)
}

fn neg(a: [f64; 3]) -> [f64; 3] {
    a.map(|x| -x)
}

fn wrap_wire(delta: [f64; 3], axis: [f64; 3]) -> Result<[f64; 3], CorrespondenceError> {
    let length2 = dot(axis, axis);
    if !length2.is_finite() || length2 <= 0.0 {
        return Err(CorrespondenceError::SingularCell {
            determinant: length2,
        });
    }
    let steps = (dot(delta, axis) / length2).round();
    Ok(axpy(delta, -steps, axis))
}

fn wrap_slab(delta: [f64; 3], u: [f64; 3], v: [f64; 3]) -> Result<[f64; 3], CorrespondenceError> {
    if plane_duals(u, v).is_none() {
        return Err(CorrespondenceError::SingularCell {
            determinant: gram_det(u, v),
        });
    }
    let reduced = lagrange_reduce(u, v);
    let Some((dual, _)) = plane_duals(reduced[0], reduced[1]) else {
        return Err(CorrespondenceError::SingularCell {
            determinant: gram_det(reduced[0], reduced[1]),
        });
    };
    let along_u = dot(delta, dual[0]).round();
    let along_v = dot(delta, dual[1]).round();
    let mut best = axpy(axpy(delta, -along_u, reduced[0]), -along_v, reduced[1]);
    let mut best_n2 = dot(best, best);
    for i in -1i32..=1 {
        for j in -1i32..=1 {
            let cand = axpy(
                axpy(delta, -(along_u + f64::from(i)), reduced[0]),
                -(along_v + f64::from(j)),
                reduced[1],
            );
            let cand_n2 = dot(cand, cand);
            // A tie, or a difference below this floor, keeps the rounded
            // image. A shorter neighbour replaces it.
            if cand_n2 + 1e-12 * (1.0 + best_n2) < best_n2 {
                best = cand;
                best_n2 = cand_n2;
            }
        }
    }
    Ok(best)
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn axpy(y: [f64; 3], alpha: f64, x: [f64; 3]) -> [f64; 3] {
    [
        y[0] + alpha * x[0],
        y[1] + alpha * x[1],
        y[2] + alpha * x[2],
    ]
}

fn gram_det(u: [f64; 3], v: [f64; 3]) -> f64 {
    let uu = dot(u, u);
    let vv = dot(v, v);
    let uv = dot(u, v);
    uu * vv - uv * uv
}

/// In-plane duals. `dual[i] · basis[j]` is the Kronecker delta, and each
/// dual lies in the plane of the basis. `None` when the pair is
/// collinear or non-finite.
fn plane_duals(u: [f64; 3], v: [f64; 3]) -> Option<([[f64; 3]; 2], f64)> {
    let uu = dot(u, u);
    let vv = dot(v, v);
    let uv = dot(u, v);
    let det = gram_det(u, v);
    let bound = 1e-24 * uu * vv;
    if !det.is_finite() || !bound.is_finite() || det <= bound {
        return None;
    }
    let inv = 1.0 / det;
    let dual_u = axpy(
        [vv * inv * u[0], vv * inv * u[1], vv * inv * u[2]],
        -uv * inv,
        v,
    );
    let dual_v = axpy(
        [uu * inv * v[0], uu * inv * v[1], uu * inv * v[2]],
        -uv * inv,
        u,
    );
    Some(([dual_u, dual_v], det))
}

/// Gauss reduction of a two-dimensional lattice basis.
fn lagrange_reduce(mut u: [f64; 3], mut v: [f64; 3]) -> [[f64; 3]; 2] {
    if dot(u, u) > dot(v, v) {
        std::mem::swap(&mut u, &mut v);
    }
    for _ in 0..128 {
        let mu = (dot(u, v) / dot(u, u)).round();
        if mu != 0.0 {
            v = axpy(v, -mu, u);
        }
        if dot(v, v) >= dot(u, u) {
            break;
        }
        std::mem::swap(&mut u, &mut v);
    }
    [u, v]
}

fn det3(m: [[f64; 3]; 3]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

fn invert_cell(m: [[f64; 3]; 3]) -> Option<([[f64; 3]; 3], f64)> {
    let det = det3(m);
    if !det.is_finite() || det.abs() < 1e-18 {
        return None;
    }
    let inv_det = 1.0 / det;
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let c10 = -(m[0][1] * m[2][2] - m[0][2] * m[2][1]);
    let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
    let c12 = -(m[0][0] * m[2][1] - m[0][1] * m[2][0]);
    let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
    let c21 = -(m[0][0] * m[1][2] - m[0][2] * m[1][0]);
    let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];
    let inv = [
        [c00 * inv_det, c10 * inv_det, c20 * inv_det],
        [c01 * inv_det, c11 * inv_det, c21 * inv_det],
        [c02 * inv_det, c12 * inv_det, c22 * inv_det],
    ];
    Some((inv, det))
}

fn cell_inverse(cell: [[f64; 3]; 3]) -> Result<[[f64; 3]; 3], CorrespondenceError> {
    match invert_cell(cell) {
        Some((inverse, _)) => Ok(inverse),
        None => Err(CorrespondenceError::SingularCell {
            determinant: det3(cell),
        }),
    }
}

/// Row vector times a row-major matrix.
fn mul_row(v: [f64; 3], m: [[f64; 3]; 3]) -> [f64; 3] {
    [
        v[0] * m[0][0] + v[1] * m[1][0] + v[2] * m[2][0],
        v[0] * m[0][1] + v[1] * m[1][1] + v[2] * m[2][1],
        v[0] * m[0][2] + v[1] * m[1][2] + v[2] * m[2][2],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::cell_vectors;

    fn close(a: [f64; 3], b: [f64; 3]) {
        for k in 0..3 {
            assert!(
                (a[k] - b[k]).abs() < 1e-9,
                "component {k}: {} vs {}",
                a[k],
                b[k]
            );
        }
    }

    #[test]
    fn orthogonal_wrap_uses_the_cell_matrix() {
        let cell = cell_vectors([10.0, 12.0, 14.0], [90.0, 90.0, 90.0]);
        let wrapped = minimum_image_delta(cell, [true, true, true], [9.0, 0.0, 0.0]).unwrap();
        close(wrapped, [-1.0, 0.0, 0.0]);
        let open = minimum_image_delta(cell, [false, true, true], [9.0, 9.0, 0.0]).unwrap();
        close(open, [9.0, -3.0, 0.0]);
    }

    #[test]
    fn round_away_is_the_library_round() {
        let two52 = 4_503_599_627_370_496.0_f64;
        for x in [
            0.0,
            0.5,
            1.5,
            2.5,
            7.25,
            two52 / 2.0 + 0.5,
            two52 - 0.5,
            two52,
            two52 + 1.0,
            1e300,
        ] {
            for y in [x, x.next_down(), x.next_up()] {
                assert_eq!(round_away(y), y.round(), "{y:e}");
                assert_eq!(round_away(-y), (-y).round(), "{y:e}");
            }
        }
        assert!(round_away(f64::NAN).is_nan());
    }

    #[test]
    fn a_lattice_vector_wraps_to_zero() {
        let cell = cell_vectors([10.0, 12.0, 14.0], [80.0, 90.0, 70.0]);
        let along_a = minimum_image_delta(cell, [true, true, true], cell[0]).unwrap();
        close(along_a, [0.0, 0.0, 0.0]);
        let along_b = minimum_image_delta(cell, [true, true, true], cell[1]).unwrap();
        close(along_b, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn a_flat_cell_is_rejected() {
        let err = minimum_image_delta([[0.0; 3]; 3], [true; 3], [1.0, 0.0, 0.0]).unwrap_err();
        assert!(matches!(err, CorrespondenceError::SingularCell { .. }));
        assert!(err.to_string().contains("singular"));
    }

    #[test]
    fn a_collapsed_slab_is_rejected() {
        let cell = [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        let err = minimum_image_delta(cell, [true, true, false], [0.1, 0.2, 0.3]).unwrap_err();
        assert!(matches!(err, CorrespondenceError::SingularCell { .. }));
        assert!(err.to_string().contains("singular"));
    }

    #[test]
    fn an_open_cell_keeps_the_cartesian_delta() {
        let delta = [1.5, -2.0, 0.25];
        let kept = minimum_image_delta([[0.0; 3]; 3], [false; 3], delta).unwrap();
        close(kept, delta);
    }

    #[test]
    fn a_wire_wraps_only_along_its_axis() {
        let cell = cell_vectors([10.0, 12.0, 14.0], [90.0, 90.0, 90.0]);
        let wrapped = minimum_image_delta(cell, [false, false, true], [1.0, 2.0, 9.0]).unwrap();
        close(wrapped, [1.0, 2.0, -5.0]);
    }

    #[test]
    fn a_near_flat_slab_keeps_a_small_out_of_plane_step() {
        let cell = cell_vectors([5.0, 5.0, 3.0], [86.892, 16.892, 70.0]);
        assert!(
            cell[2][2].abs() < 1e-6,
            "c_z {} should be near 1e-8",
            cell[2][2]
        );
        let delta = [0.02, -0.01, 0.275];
        let wrapped = minimum_image_delta(cell, [true, true, false], delta).unwrap();
        close(wrapped, delta);
        assert!(
            wrapped.iter().all(|component| component.abs() < 1.0),
            "{wrapped:?}"
        );
    }
}
