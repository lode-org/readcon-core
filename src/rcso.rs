//! RCSO cooked SoA bytes for a caller-side `MPI_Bcast` and for the cooked
//! tier of readcon-db.
//!
//! Layout version 1, little-endian, with no padding between blocks. `n` is
//! `natoms`.
//!
//! | Block | Bytes | Content |
//! |---|---|---|
//! | magic | 4 | `RCSO` |
//! | version | 4 | `u32`, 1 |
//! | natoms | 4 | `u32` |
//! | flags | 4 | `u32`, bit 0 forces, bit 1 velocities, bits 2 to 6 extended |
//! | dtype | 1 | [`RCSO_DTYPE_F64`] |
//! | pad, reserved | 3 + 4 | written as 0, not read |
//! | positions | 24 n | `f64`, x y z per atom |
//! | forces | 24 n | as positions, only with bit 0 |
//! | velocities | 24 n | as positions, only with bit 1 |
//!
//! [`Rcso`] writes and reads these. [`RcsoExtended`] sets bits 2 to 6
//! together and appends:
//!
//! | Block | Bytes | Content |
//! |---|---|---|
//! | mass mode | 1 | 1 when all atoms share one mass, 0 otherwise and without atoms |
//! | masses | 8 or 8 n | `f64`, one value in mode 1, one per atom in mode 0 |
//! | constraint mode | 1 | 1 when an atom has a fixed axis, else 0 |
//! | constraints | 0 or 3 n | mode 1 only: one byte per axis, 1 is fixed |
//! | cell | 72 | `f64`, the three cell vectors by row |
//! | energy | 8 + 1 | `f64`, then 1 when the frame has an energy |
//! | frame index | 8 + 1 | `u64`, then 1 when the frame has an index |
//! | pbc | 3 + 1 | one byte per axis, then 1 when the frame has the key |
//! | run count | 4 | `u32` |
//! | symbol runs | 6 + length each | atom count `u32`, symbol length `u16`, UTF-8 symbol |
//!
//! The run counts add up to `n`, and an extended blob ends after the last
//! run. Bit 3 stands for atomic numbers, which follow from the symbols and
//! have no block. A value whose presence byte is 0 is written as 0.
//! [`Rcso::decode`] stops after the numeric columns, so it also reads an
//! extended blob.
//!
//! An `RCSB` envelope holds many blobs: magic `RCSB`, version `u32` (1),
//! blob count `u32`, then a `u32` length and the bytes of each blob.
//!
//! This crate never calls `MPI_Init` or names WORLD. Rank 0 encodes;
//! the caller broadcasts; workers decode.
//!
//! [`RCSO_DTYPE_F64`]: crate::rcso::RCSO_DTYPE_F64
//! [`Rcso`]: crate::rcso::Rcso
//! [`Rcso::decode`]: crate::rcso::Rcso::decode
//! [`RcsoExtended`]: crate::rcso::RcsoExtended

use std::borrow::Cow;

use crate::error::ParseError;
use crate::types::ConFrame;

/// Four-byte magic of a blob.
pub const RCSO_MAGIC: &[u8; 4] = b"RCSO";
/// Layout version 1.
pub const RCSO_VERSION: u32 = 1;
/// Positions/forces/velocities stored as f64.
pub const RCSO_DTYPE_F64: u8 = 0;
/// Bit 0: forces block present.
pub const RCSO_FLAG_FORCES: u32 = 1 << 0;
/// Bit 1: velocities block present.
pub const RCSO_FLAG_VELOCITIES: u32 = 1 << 1;
/// Bits 2 to 6: masses, atomic numbers, constraints, cell, and the rest.
const EXTENDED_FLAGS: u32 = 0b111_1100;

const HEADER_LEN: usize = 24;

/// Length-prefixed RCSO blobs for one collective (ADIOS BP5 grain: many frames).
pub const RCSB_MAGIC: &[u8; 4] = b"RCSB";
/// Batch envelope version 1.
pub const RCSB_VERSION: u32 = 1;

/// Decoded cooked numerics.
#[derive(Clone, Debug, PartialEq)]
pub struct Rcso {
    pub natoms: u32,
    pub positions: Vec<[f64; 3]>,
    pub forces: Option<Vec<[f64; 3]>>,
    pub velocities: Option<Vec<[f64; 3]>>,
}

fn err(msg: impl Into<String>) -> ParseError {
    ParseError::ValidationError(msg.into())
}

impl Rcso {
    /// Pack one parsed frame. CON text stays the authority.
    pub fn encode_frame(frame: &ConFrame) -> Result<Vec<u8>, ParseError> {
        let n = frame.atom_data.len();
        if n > u32::MAX as usize {
            return Err(err("too many atoms for RCSO"));
        }
        let natoms = n as u32;
        let has_f = frame.atom_data.iter().any(|a| a.force().is_some());
        let has_v = frame.atom_data.iter().any(|a| a.velocity().is_some());
        let mut flags = 0u32;
        if has_f {
            flags |= RCSO_FLAG_FORCES;
        }
        if has_v {
            flags |= RCSO_FLAG_VELOCITIES;
        }

        let mut out =
            Vec::with_capacity(HEADER_LEN + n * 3 * 8 * (1 + has_f as usize + has_v as usize));
        out.extend_from_slice(RCSO_MAGIC);
        out.extend_from_slice(&RCSO_VERSION.to_le_bytes());
        out.extend_from_slice(&natoms.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.push(RCSO_DTYPE_F64);
        out.extend_from_slice(&[0u8; 3]);
        out.extend_from_slice(&0u32.to_le_bytes());

        for index in 0..frame.atom_data.len() {
            for c in frame.xyz_at(index) {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        if has_f {
            for a in &frame.atom_data {
                let f = a.force().unwrap_or([0.0; 3]);
                for c in f {
                    out.extend_from_slice(&c.to_le_bytes());
                }
            }
        }
        if has_v {
            for a in &frame.atom_data {
                let v = a.velocity().unwrap_or([0.0; 3]);
                for c in v {
                    out.extend_from_slice(&c.to_le_bytes());
                }
            }
        }
        Ok(out)
    }

    /// Decode the numeric columns of a v1 RCSO blob. Bytes after them, such as
    /// the blocks of [`RcsoExtended`], are not read.
    pub fn decode(bytes: &[u8]) -> Result<Self, ParseError> {
        let (natoms, flags, mut body) = split_header(bytes)?;
        Self::take_columns(natoms, flags, &mut body)
    }

    fn take_columns(natoms: u32, flags: u32, body: &mut &[u8]) -> Result<Self, ParseError> {
        let mut column = || -> Result<Vec<[f64; 3]>, ParseError> {
            let rows = take_chunks::<24>(body, natoms as usize)
                .ok_or_else(|| err("RCSO truncated body"))?;
            Ok(rows.iter().map(vec3).collect())
        };
        Ok(Self {
            natoms,
            positions: column()?,
            forces: match flags & RCSO_FLAG_FORCES {
                0 => None,
                _ => Some(column()?),
            },
            velocities: match flags & RCSO_FLAG_VELOCITIES {
                0 => None,
                _ => Some(column()?),
            },
        })
    }
}

/// The numeric columns of a frame and its masses, constraints, cell, energy,
/// frame index, pbc, and symbols: a blob with flag bits 2 to 6.
///
/// The `[f64; 3]` and `[u8; 3]` columns are contiguous, so `as_flattened`
/// gives them as one row-major slice without a copy.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct RcsoExtended {
    /// Atom count, positions, and the optional forces and velocities.
    pub numeric: Rcso,
    /// One mass per atom.
    pub masses: Vec<f64>,
    /// One row per atom, with 1 on a fixed axis and 0 on a free one.
    pub constraints: Vec<[u8; 3]>,
    /// Cell vectors, one per row.
    pub cell: [[f64; 3]; 3],
    /// Total energy, when the frame has one.
    pub energy: Option<f64>,
    /// Frame index, when the frame has one.
    pub frame_index: Option<u64>,
    /// Periodic axes, when the frame has a `pbc` key.
    pub pbc: Option<[bool; 3]>,
    /// Symbol and atom count of each run, in atom order. The counts are at
    /// least 1 and add up to `numeric.natoms`.
    pub symbol_runs: Vec<(String, u32)>,
}

impl RcsoExtended {
    /// Pack one parsed frame: the columns of [`Rcso::encode_frame`], then the
    /// extended blocks. CON text stays the authority.
    pub fn encode_frame(frame: &ConFrame) -> Result<Vec<u8>, ParseError> {
        let mut out = Rcso::encode_frame(frame)?;
        // Bits 2 to 6 are in the low byte of the little-endian flags word.
        out[12] |= EXTENDED_FLAGS as u8;

        let n = frame.atom_data.len();
        let masses: Cow<[f64]> = match frame.masses.f64_slice() {
            Some(column) => column.into(),
            None => (0..frame.masses.len())
                .map(|i| frame.masses.get_f64(i))
                .collect(),
        };
        if masses.len() != n {
            return Err(err(format!(
                "RCSO has {} masses for {n} atoms",
                masses.len()
            )));
        }
        let stored = match &*masses {
            [first, rest @ ..] if rest.iter().all(|m| m.to_bits() == first.to_bits()) => {
                out.push(1);
                &masses[..1]
            }
            _ => {
                out.push(0);
                &masses[..]
            }
        };
        out.extend(stored.iter().flat_map(|m| m.to_le_bytes()));

        let fixed = frame.atom_data.iter().map(|atom| atom.fixed());
        let any_fixed = fixed.clone().any(|axes| axes != [false; 3]);
        out.push(any_fixed.into());
        if any_fixed {
            out.extend(fixed.flatten().map(u8::from));
        }

        for value in frame.header.cell_matrix().as_flattened() {
            out.extend_from_slice(&value.to_le_bytes());
        }
        let energy = frame.header.energy();
        out.extend_from_slice(&energy.unwrap_or(0.0).to_le_bytes());
        out.push(energy.is_some().into());
        let frame_index = frame.header.frame_index();
        out.extend_from_slice(&frame_index.unwrap_or(0).to_le_bytes());
        out.push(frame_index.is_some().into());
        let pbc = frame.header.pbc();
        out.extend_from_slice(&pbc.unwrap_or_default().map(u8::from));
        out.push(pbc.is_some().into());

        let runs = symbol_runs(frame);
        out.extend_from_slice(&(runs.len() as u32).to_le_bytes());
        for (symbol, count) in runs {
            let len = u16::try_from(symbol.len())
                .map_err(|_| err("RCSO symbol is longer than 65535 bytes"))?;
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(symbol.as_bytes());
        }
        Ok(out)
    }

    /// Decode a v1 RCSO blob that carries the extended blocks. A blob without
    /// all of flag bits 2 to 6, or with bytes after the last symbol run, is an
    /// error.
    pub fn decode(bytes: &[u8]) -> Result<Self, ParseError> {
        let (natoms, flags, mut body) = split_header(bytes)?;
        if flags & EXTENDED_FLAGS != EXTENDED_FLAGS {
            return Err(err("RCSO has no extended blocks"));
        }
        let numeric = Rcso::take_columns(natoms, flags, &mut body)?;
        Self::take_blocks(numeric, body).ok_or_else(|| err("RCSO malformed extended blocks"))
    }

    fn take_blocks(numeric: Rcso, mut body: &[u8]) -> Option<Self> {
        let n = numeric.natoms as usize;
        let masses = match take(&mut body)? {
            [0u8] => take_chunks(&mut body, n)?
                .iter()
                .map(|mass| f64::from_le_bytes(*mass))
                .collect(),
            [1] => vec![f64::from_le_bytes(take(&mut body)?); n],
            _ => return None,
        };
        let constraints = match take(&mut body)? {
            [0u8] => vec![[0; 3]; n],
            [1] => take_chunks(&mut body, n)?.to_vec(),
            _ => return None,
        };
        let cell = [
            vec3(&take(&mut body)?),
            vec3(&take(&mut body)?),
            vec3(&take(&mut body)?),
        ];
        let energy = f64::from_le_bytes(take(&mut body)?);
        let [energy_set] = take(&mut body)?;
        let frame_index = u64::from_le_bytes(take(&mut body)?);
        let [frame_index_set] = take(&mut body)?;
        let [x, y, z, pbc_set] = take(&mut body)?;

        // A run holds at least one atom, and the positions already read bound
        // `n` by the input length.
        let run_count = u32::from_le_bytes(take(&mut body)?) as usize;
        if run_count > n {
            return None;
        }
        let mut symbol_runs = Vec::with_capacity(run_count);
        let mut left = numeric.natoms;
        for _ in 0..run_count {
            let count = u32::from_le_bytes(take(&mut body)?);
            if count == 0 {
                return None;
            }
            left = left.checked_sub(count)?;
            let len = u16::from_le_bytes(take(&mut body)?);
            let symbol = std::str::from_utf8(body.split_off(..usize::from(len))?).ok()?;
            symbol_runs.push((symbol.to_owned(), count));
        }
        (left == 0 && body.is_empty()).then_some(Self {
            numeric,
            masses,
            constraints,
            cell,
            energy: (energy_set != 0).then_some(energy),
            frame_index: (frame_index_set != 0).then_some(frame_index),
            pbc: (pbc_set != 0).then_some([x != 0, y != 0, z != 0]),
            symbol_runs,
        })
    }
}

/// One run per type block when every block holds a single symbol, so that two
/// blocks of one symbol stay apart. Otherwise one run per stretch of equal
/// symbols.
fn symbol_runs(frame: &ConFrame) -> Vec<(&str, u32)> {
    let mut rest = &frame.atom_data[..];
    let blocks: Option<Vec<_>> = frame
        .header
        .natms_per_type
        .iter()
        .map(|&count| {
            let (first, others) = rest.split_off(..count)?.split_first()?;
            let same = others.iter().all(|atom| atom.symbol == first.symbol);
            same.then_some((&*first.symbol, count as u32))
        })
        .collect();
    match blocks {
        Some(blocks) if rest.is_empty() => blocks,
        _ => frame
            .atom_data
            .chunk_by(|a, b| a.symbol == b.symbol)
            .map(|run| (&*run[0].symbol, run.len() as u32))
            .collect(),
    }
}

/// Atom count, flags, and the bytes after the header.
fn split_header(bytes: &[u8]) -> Result<(u32, u32, &[u8]), ParseError> {
    let [magic, version, natoms, flags, [dtype, ..], _reserved, ..] = bytes.as_chunks::<4>().0
    else {
        return Err(err("RCSO truncated header"));
    };
    if magic != RCSO_MAGIC {
        return Err(err("RCSO bad magic"));
    }
    let version = u32::from_le_bytes(*version);
    if version != RCSO_VERSION {
        return Err(err(format!("RCSO unsupported version {version}")));
    }
    if *dtype != RCSO_DTYPE_F64 {
        return Err(err(format!("RCSO unsupported dtype {dtype}")));
    }
    Ok((
        u32::from_le_bytes(*natoms),
        u32::from_le_bytes(*flags),
        &bytes[HEADER_LEN..],
    ))
}

/// The next `N` bytes.
fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = bytes.split_first_chunk()?;
    *bytes = rest;
    Some(*head)
}

/// The next `count` items of `N` bytes.
fn take_chunks<'a, const N: usize>(bytes: &mut &'a [u8], count: usize) -> Option<&'a [[u8; N]]> {
    let items = bytes.split_off(..count.checked_mul(N)?)?;
    Some(items.as_chunks().0)
}

fn vec3(bytes: &[u8; 24]) -> [f64; 3] {
    let words = bytes.as_chunks::<8>().0;
    std::array::from_fn(|axis| f64::from_le_bytes(words[axis]))
}

/// Pack many RCSO blobs into one RCSB envelope (one Bcast).
pub fn encode_batch(blobs: &[Vec<u8>]) -> Result<Vec<u8>, ParseError> {
    if blobs.len() > u32::MAX as usize {
        return Err(err("too many frames in RCSB batch"));
    }
    let mut out = Vec::new();
    out.extend_from_slice(RCSB_MAGIC);
    out.extend_from_slice(&RCSB_VERSION.to_le_bytes());
    out.extend_from_slice(&(blobs.len() as u32).to_le_bytes());
    for b in blobs {
        if b.len() > u32::MAX as usize {
            return Err(err("RCSO blob exceeds u32 length"));
        }
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    }
    Ok(out)
}

/// Split an RCSB envelope into RCSO blobs.
pub fn decode_batch(bytes: &[u8]) -> Result<Vec<Vec<u8>>, ParseError> {
    let [magic, version, count, ..] = bytes.as_chunks::<4>().0 else {
        return Err(err("RCSB truncated header"));
    };
    if magic != RCSB_MAGIC {
        return Err(err("RCSB bad magic"));
    }
    let version = u32::from_le_bytes(*version);
    if version != RCSB_VERSION {
        return Err(err(format!("RCSB unsupported version {version}")));
    }
    let count = u32::from_le_bytes(*count) as usize;
    let mut rest = &bytes[12..];
    // Every blob needs its length word, so a false count reserves no more
    // than the input can fill.
    let mut out = Vec::with_capacity(count.min(rest.len() / 4));
    for _ in 0..count {
        let len = take(&mut rest).ok_or_else(|| err("RCSB truncated length"))?;
        let blob = rest
            .split_off(..u32::from_le_bytes(len) as usize)
            .ok_or_else(|| err("RCSB truncated blob"))?;
        out.push(blob.to_vec());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iterators::ConFrameIterator;

    fn first_frame(text: &str) -> ConFrame {
        ConFrameIterator::new(text)
            .next()
            .expect("frame")
            .expect("parse")
    }

    #[test]
    fn v2_minimal_roundtrip_positions() {
        let text = include_str!("../resources/conformance/valid/v2_minimal.con");
        let frame = first_frame(text);
        let blob = Rcso::encode_frame(&frame).unwrap();
        assert_eq!(&blob[0..4], b"RCSO");
        assert_eq!(u32::from_le_bytes(blob[4..8].try_into().unwrap()), 1);
        let got = Rcso::decode(&blob).unwrap();
        assert_eq!(got.natoms as usize, frame.atom_data.len());
        assert!(got.forces.is_none());
        assert!(got.velocities.is_none());
        for (index, p) in got.positions.iter().enumerate() {
            assert_eq!(frame.xyz_at(index), *p);
        }
    }

    #[test]
    fn forces_fixture_keeps_force_block() {
        let text = include_str!("../resources/test/tiny_cuh2_forces.con");
        let frame = first_frame(text);
        assert!(frame.atom_data.iter().any(|a| a.force().is_some()));
        let blob = Rcso::encode_frame(&frame).unwrap();
        let flags = u32::from_le_bytes(blob[12..16].try_into().unwrap());
        assert_ne!(flags & RCSO_FLAG_FORCES, 0);
        let got = Rcso::decode(&blob).unwrap();
        let forces = got.forces.expect("forces");
        for (a, f) in frame.atom_data.iter().zip(&forces) {
            assert_eq!(a.force().unwrap_or([0.0; 3]), *f);
        }
    }

    #[test]
    fn rejects_bad_magic() {
        assert!(Rcso::decode(b"NOPE").is_err());
    }

    #[test]
    fn rejects_truncated_and_bad_fields() {
        assert!(Rcso::decode(&[0u8; 8]).is_err());
        let frame = first_frame(include_str!(
            "../resources/conformance/valid/v2_minimal.con"
        ));
        let good = Rcso::encode_frame(&frame).unwrap();
        let mut ver = good.clone();
        ver[4..8].copy_from_slice(&2u32.to_le_bytes());
        assert!(Rcso::decode(&ver).is_err());
        let mut dt = good.clone();
        dt[16] = 1;
        assert!(Rcso::decode(&dt).is_err());
        assert!(Rcso::decode(&good[..20]).is_err());
        assert!(decode_batch(b"xxxx").is_err());
        assert!(decode_batch(b"RCSB\x02\x00\x00\x00\x00\x00\x00\x00").is_err());
    }

    #[test]
    fn velocities_fixture_keeps_velocity_block() {
        let text = include_str!("../resources/test/tiny_cuh2.convel");
        let frame = first_frame(text);
        assert!(frame.atom_data.iter().any(|a| a.velocity().is_some()));
        let blob = Rcso::encode_frame(&frame).unwrap();
        let flags = u32::from_le_bytes(blob[12..16].try_into().unwrap());
        assert_ne!(flags & RCSO_FLAG_VELOCITIES, 0);
        let got = Rcso::decode(&blob).unwrap();
        let vels = got.velocities.expect("velocities");
        for (a, v) in frame.atom_data.iter().zip(&vels) {
            assert_eq!(a.velocity().unwrap_or([0.0; 3]), *v);
        }
    }

    #[test]
    fn rcsb_batch_holds_two_blobs() {
        let text = include_str!("../resources/conformance/valid/v2_minimal.con");
        let frame = first_frame(text);
        let a = Rcso::encode_frame(&frame).unwrap();
        let b = a.clone();
        let batch = encode_batch(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(&batch[0..4], b"RCSB");
        let parts = decode_batch(&batch).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], a);
        assert_eq!(parts[1], b);
    }

    /// Fixture text and the blob that readcon-db 0.4.1 at 4870d74, built with
    /// readcon-core 0.27.3, made of its frame with `CookedSoa::encode_frame`.
    /// The `.rcso` files are that output, unedited.
    const GOLDEN: [(&str, &[u8]); 4] = [
        (
            include_str!("../resources/conformance/valid/v2_minimal.con"),
            include_bytes!("../resources/test/rcso/minimal.rcso"),
        ),
        (
            include_str!("../resources/conformance/valid/zero_atom.con"),
            include_bytes!("../resources/test/rcso/zero_atom.rcso"),
        ),
        (
            include_str!("../resources/test/tiny_cuh2_vel_forces.con"),
            include_bytes!("../resources/test/rcso/vel_forces.rcso"),
        ),
        (
            include_str!("../resources/test/rcso/edge.con"),
            include_bytes!("../resources/test/rcso/edge.rcso"),
        ),
    ];
    const EDGE: &[u8] = GOLDEN[3].1;
    /// Offset in `EDGE` of the run count, which three runs follow.
    const EDGE_RUNS: usize = EDGE.len() - (4 + 7 + 7 + 8);

    #[test]
    fn extended_encoder_writes_the_golden_blobs() {
        for (text, blob) in GOLDEN {
            let frame = first_frame(text);
            assert_eq!(RcsoExtended::encode_frame(&frame).unwrap(), blob);

            let numeric = Rcso::encode_frame(&frame).unwrap();
            let mut prefix = blob[..numeric.len()].to_vec();
            prefix[12] &= !(EXTENDED_FLAGS as u8);
            assert_eq!(numeric, prefix);
        }
    }

    #[test]
    fn extended_decoder_reads_the_golden_blobs() {
        for (text, blob) in GOLDEN {
            let frame = first_frame(text);
            let got = RcsoExtended::decode(blob).unwrap();
            assert_eq!(got.numeric, Rcso::decode(blob).unwrap());
            assert_eq!(got.numeric.natoms as usize, frame.atom_data.len());
            let masses: Vec<_> = (0..frame.masses.len())
                .map(|i| frame.masses.get_f64(i))
                .collect();
            assert_eq!(got.masses, masses);
            let fixed: Vec<_> = frame
                .atom_data
                .iter()
                .map(|atom| atom.fixed().map(u8::from))
                .collect();
            assert_eq!(got.constraints, fixed);
            assert_eq!(got.cell, frame.header.cell_matrix());
            assert_eq!(got.energy, frame.header.energy());
            assert_eq!(got.frame_index, frame.header.frame_index());
            assert_eq!(got.pbc, frame.header.pbc());
            let symbols = got
                .symbol_runs
                .iter()
                .flat_map(|(symbol, count)| std::iter::repeat_n(symbol.as_str(), *count as usize));
            assert!(symbols.eq(frame.atom_data.iter().map(|atom| &*atom.symbol)));
        }
        let edge = RcsoExtended::decode(EDGE).unwrap();
        assert_eq!(edge.frame_index, Some((1 << 53) + 3));
        assert_eq!(edge.pbc, Some([true, false, true]));
        assert_eq!(edge.constraints[1], [1, 0, 1]);
        let runs = [("H", 1), ("H", 2), ("Cu", 1)].map(|(symbol, count)| (symbol.into(), count));
        assert_eq!(edge.symbol_runs, runs);
    }

    #[test]
    fn symbol_runs_follow_the_atoms_when_a_type_block_is_mixed() {
        let mut frame = first_frame(GOLDEN[3].0);
        frame.atom_data[2].symbol = "Cu".into();
        let blob = RcsoExtended::encode_frame(&frame).unwrap();
        let runs = [("H", 2), ("Cu", 2)].map(|(symbol, count)| (symbol.into(), count));
        assert_eq!(RcsoExtended::decode(&blob).unwrap().symbol_runs, runs);
    }

    #[test]
    fn other_float_storage_gives_float64_masses() {
        use crate::storage_dtype::{ElementKind, StorageDtypes};
        let mut frame = first_frame(GOLDEN[3].0);
        frame.project_storage_dtypes(&StorageDtypes {
            masses: ElementKind::Float32,
            ..StorageDtypes::default()
        });
        let blob = RcsoExtended::encode_frame(&frame).unwrap();
        let masses = [1.008f32, 2.014, 2.014, 63.546].map(f64::from);
        assert_eq!(RcsoExtended::decode(&blob).unwrap().masses, masses);
    }

    #[test]
    fn extended_decoder_rejects_malformed_blobs() {
        let numeric = Rcso::encode_frame(&first_frame(GOLDEN[3].0)).unwrap();
        assert!(RcsoExtended::decode(&numeric).is_err());
        for (_, blob) in GOLDEN {
            for len in 0..blob.len() {
                assert!(RcsoExtended::decode(&blob[..len]).is_err(), "{len} bytes");
            }
            assert!(RcsoExtended::decode(&[blob, b"\0"].concat()).is_err());
            for bit in 2..=6 {
                let mut partial = blob.to_vec();
                partial[12] &= !(1 << bit);
                assert!(RcsoExtended::decode(&partial).is_err(), "flag bit {bit}");
            }
            for at in 0..blob.len() {
                for byte in [0, 1, 0x7f, 0xff] {
                    let mut edited = blob.to_vec();
                    edited[at] = byte;
                    let Ok(got) = RcsoExtended::decode(&edited) else {
                        continue;
                    };
                    let n = got.numeric.natoms as usize;
                    assert_eq!(got.numeric.positions.len(), n);
                    assert_eq!(got.masses.len(), n);
                    assert_eq!(got.constraints.len(), n);
                    let counts = got.symbol_runs.iter().map(|(_, count)| *count as usize);
                    assert_eq!(counts.sum::<usize>(), n);
                }
            }
        }

        for (at, word) in [
            (8, u32::MAX),
            (EDGE_RUNS, u32::MAX),
            (EDGE_RUNS, 2),
            (EDGE_RUNS + 4, u32::MAX),
            (EDGE_RUNS + 4, 2),
        ] {
            let mut edited = EDGE.to_vec();
            edited[at..at + 4].copy_from_slice(&word.to_le_bytes());
            assert!(RcsoExtended::decode(&edited).is_err(), "{word} at {at}");
        }

        // An empty first run, with counts that still add up.
        let mut empty = EDGE.to_vec();
        empty[EDGE_RUNS + 4] = 0;
        empty[EDGE_RUNS + 11] += 1;
        assert!(RcsoExtended::decode(&empty).is_err());
    }

    #[test]
    fn a_value_with_a_zero_presence_byte_is_absent() {
        let absent = RcsoExtended::decode(EDGE).unwrap();
        assert_eq!(absent.energy, None);
        // Energy, frame index, and pbc with their presence bytes.
        let energy = EDGE_RUNS - (4 + 9 + 9);
        let mut edited = EDGE.to_vec();
        edited[energy..energy + 8].copy_from_slice(&(-1.5f64).to_le_bytes());
        assert_eq!(RcsoExtended::decode(&edited).unwrap(), absent);
        edited[energy + 8] = 1;
        assert_eq!(RcsoExtended::decode(&edited).unwrap().energy, Some(-1.5));
    }

    #[test]
    fn batch_count_and_length_are_checked_against_the_input() {
        let header = b"RCSB\x01\0\0\0";
        let count = [&header[..], b"\xff\xff\xff\xff"].concat();
        assert!(decode_batch(&count).is_err());
        let length = [&header[..], b"\x01\0\0\0\xff\xff\xff\xff"].concat();
        assert!(decode_batch(&length).is_err());
    }
}
