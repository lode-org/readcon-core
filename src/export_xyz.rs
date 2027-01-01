//! Extended-XYZ egress writer for ASE-compatible on-disk handoff.
//!
//! Writes [`ConFrame`] instances as extended-XYZ (`Lattice`, `Properties`,
//! `pbc`, optional energy scalar, and per-atom `forces` when present) so
//! downstream crates such as `readcon-db` share one canonical egress writer
//! alongside [`crate::extxyz_scan`] ingress and [`crate::writer`].

use std::io::{self, Write};

use crate::types::{ConFrame, FrameHeader};

/// Convert orthorhombic box lengths `[lx, ly, lz]` to row-major 3x3 cell edges.
#[inline]
fn boxl_to_edges33(boxl: &[f64; 3]) -> [f64; 9] {
    [boxl[0], 0.0, 0.0, 0.0, boxl[1], 0.0, 0.0, 0.0, boxl[2]]
}

/// Convert crystallographic lengths `[lx, ly, lz]` and angles `[alpha, beta, gamma]`
/// (degrees) into a row-major 3x3 cell edge matrix `[ax, ay, az, bx, by, bz, cx, cy, cz]`.
pub fn boxl_angles_to_edges33(boxl: &[f64; 3], angles: &[f64; 3]) -> [f64; 9] {
    let ortho = angles.iter().all(|&a| a == 0.0 || (a - 90.0).abs() < 1e-9);
    if ortho {
        return boxl_to_edges33(boxl);
    }
    let (lx, ly, lz) = (boxl[0], boxl[1], boxl[2]);
    let tri =
        rgsafemath_core::triclinic_cell_certified(lx, ly, lz, angles[0], angles[1], angles[2]);
    if tri.h.iter().all(|v| v.is_finite()) {
        return tri.h;
    }
    let cos_a = rgsafemath_core::cos_deg_certified(angles[0]);
    let cos_b = rgsafemath_core::cos_deg_certified(angles[1]);
    let cos_g = rgsafemath_core::cos_deg_certified(angles[2]);
    let sin_g = rgsafemath_core::sin_deg_certified(angles[2]);
    let ax = lx;
    let bx = ly * cos_g;
    let by = ly * sin_g;
    let cx = lz * cos_b;
    let cy = lz * (cos_a - cos_b * cos_g) / sin_g;
    let cz = (lz * lz - cx * cx - cy * cy).max(0.0).sqrt();
    [ax, 0.0, 0.0, bx, by, 0.0, cx, cy, cz]
}

/// Extract row-major 3x3 lattice edge vectors from a [`FrameHeader`].
///
/// Prefers an explicit 3x3 `metadata["lattice_vectors"]` matrix when well-formed,
/// falling back to [`boxl_angles_to_edges33`] from `header.boxl` and `header.angles`.
pub fn edges33_from_header(header: &FrameHeader) -> [f64; 9] {
    if let Some(arr) = header
        .metadata
        .get("lattice_vectors")
        .and_then(|v| v.as_array())
        && arr.len() == 3
    {
        let mut out = [0.0f64; 9];
        let mut ok = true;
        for (i, row) in arr.iter().enumerate() {
            let Some(r) = row.as_array() else {
                ok = false;
                break;
            };
            if r.len() != 3 {
                ok = false;
                break;
            }
            for (j, c) in r.iter().enumerate() {
                let Some(x) = c.as_f64() else {
                    ok = false;
                    break;
                };
                out[i * 3 + j] = x;
            }
        }
        if ok {
            return out;
        }
    }
    boxl_angles_to_edges33(&header.boxl, &header.angles)
}

/// Write one [`ConFrame`] as ASE-compatible extended-XYZ (`Lattice`, `Properties`,
/// `pbc`, optional scalar energy under `energy_key`, and per-atom `forces` if present).
pub fn write_frame_extxyz<W: Write>(
    w: &mut W,
    frame: &ConFrame,
    energy_key: &str,
) -> io::Result<()> {
    let n = frame.atom_data.len();
    writeln!(w, "{n}")?;

    let e = edges33_from_header(&frame.header);
    let lattice = format!(
        "{:.10} {:.10} {:.10} {:.10} {:.10} {:.10} {:.10} {:.10} {:.10}",
        e[0], e[1], e[2], e[3], e[4], e[5], e[6], e[7], e[8]
    );

    let mut energy = None;
    if let Some(v) = frame.header.metadata.get("energy") {
        if let Some(f) = v.as_f64() {
            energy = Some(f);
        } else if let Some(s) = v.as_str() {
            energy = s.parse().ok();
        }
    }

    let has_forces = frame.atom_data.iter().any(|a| a.force().is_some());
    let props = if has_forces {
        "species:S:1:pos:R:3:forces:R:3"
    } else {
        "species:S:1:pos:R:3"
    };

    let pbc = frame.header.pbc().unwrap_or([true, true, true]);
    let tf = |b: bool| if b { "T" } else { "F" };
    write!(
        w,
        "Lattice=\"{lattice}\" Properties={props} pbc=\"{} {} {}\"",
        tf(pbc[0]),
        tf(pbc[1]),
        tf(pbc[2])
    )?;
    if let Some(val) = energy {
        write!(w, " {energy_key}={val:.10}")?;
    }
    writeln!(w)?;

    for (i, a) in frame.atom_data.iter().enumerate() {
        let xyz = frame.xyz_at(i);
        write!(
            w,
            "{:<2} {:16.10} {:16.10} {:16.10}",
            a.symbol, xyz[0], xyz[1], xyz[2]
        )?;
        if has_forces {
            let f = a.force().unwrap_or([0.0; 3]);
            write!(w, " {:16.10} {:16.10} {:16.10}", f[0], f[1], f[2])?;
        }
        writeln!(w)?;
    }
    Ok(())
}

/// Write a slice of [`ConFrame`]s as an extended-XYZ trajectory stream.
pub fn write_frames_extxyz<W: Write>(
    w: &mut W,
    frames: &[ConFrame],
    energy_key: &str,
) -> io::Result<()> {
    for fr in frames {
        write_frame_extxyz(w, fr, energy_key)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::extxyz_scan::tables_from_extxyz_bytes;
    use crate::types::ConFrameBuilder;

    fn sample_frame(with_forces: bool, energy: Option<f64>) -> ConFrame {
        let mut b = ConFrameBuilder::new([10.0, 12.0, 15.0], [90.0, 90.0, 90.0]);
        let mut meta = BTreeMap::new();
        if let Some(e) = energy {
            meta.insert("energy".to_string(), json!(e));
        }
        b.metadata(meta);
        b.add_atom("Si", 1.25, 2.5, 3.75, [false; 3], 0, 28.085);
        b.add_atom("Ge", 4.0, 5.0, 6.0, [false; 3], 1, 72.63);
        let mut frame = b.build().expect("valid frame");
        if with_forces {
            frame.atom_data[0].set_force(Some([0.1, -0.2, 0.3]));
            frame.atom_data[1].set_force(Some([-0.1, 0.2, -0.3]));
        }
        frame
    }

    #[test]
    fn extxyz_roundtrips_orthorhombic_positions_energy_and_forces() {
        let frame = sample_frame(true, Some(-123.456789));
        let mut buf = Vec::new();
        write_frame_extxyz(&mut buf, &frame, "energy").expect("write extxyz");
        let text = String::from_utf8(buf.clone()).expect("utf8");
        assert!(text.contains("Properties=species:S:1:pos:R:3:forces:R:3"));
        assert!(text.contains("pbc=\"T T T\""));
        assert!(text.contains("energy=-123.4567890000"));

        let tables = tables_from_extxyz_bytes(&buf).expect("parse written extxyz");
        assert_eq!(tables.n_frames, 1);
        assert_eq!(tables.n_atoms, 2);
        assert!((tables.positions[0] - 1.25).abs() < 1e-9);
        assert!((tables.positions[4] - 5.0).abs() < 1e-9);
        assert!((tables.cell[0] - 10.0).abs() < 1e-9);
        assert!((tables.cell[1] - 12.0).abs() < 1e-9);
        assert!((tables.cell[2] - 15.0).abs() < 1e-9);
        let fcol = tables
            .columns
            .iter()
            .find(|c| c.name == "forces")
            .expect("forces column parsed");
        assert_eq!(fcol.width, 3);
        assert!((fcol.real[0] - 0.1).abs() < 1e-9);
        assert!((fcol.real[5] + 0.3).abs() < 1e-9);
    }

    #[test]
    fn extxyz_uses_lattice_vectors_metadata_and_custom_pbc_without_forces() {
        let mut b = ConFrameBuilder::new([5.0, 5.0, 5.0], [90.0, 90.0, 60.0]);
        let mut meta = BTreeMap::new();
        meta.insert(
            "lattice_vectors".to_string(),
            json!([[5.0, 0.0, 0.0], [2.5, 4.3301270189, 0.0], [0.0, 0.0, 8.0]]),
        );
        meta.insert("pbc".to_string(), json!([true, true, false]));
        b.metadata(meta);
        b.add_atom("Cu", 0.0, 0.0, 1.0, [false; 3], 0, 63.546);
        let frame = b.build().expect("valid frame");

        let edges = edges33_from_header(&frame.header);
        assert!((edges[3] - 2.5).abs() < 1e-9);
        assert!((edges[8] - 8.0).abs() < 1e-9);

        let mut buf = Vec::new();
        write_frames_extxyz(&mut buf, &[frame.clone(), frame], "REF_energy").expect("write");
        let text = String::from_utf8(buf.clone()).expect("utf8");
        assert!(text.contains("Properties=species:S:1:pos:R:3 pbc=\"T T F\""));
        assert!(!text.contains("REF_energy="));

        let tables = tables_from_extxyz_bytes(&buf).expect("parse multi-frame extxyz");
        assert_eq!(tables.n_frames, 2);
        assert_eq!(tables.n_atoms, 1);
    }

    #[test]
    fn triclinic_boxl_angles_converts_to_upper_lower_cell_edges() {
        let edges = boxl_angles_to_edges33(&[10.0, 10.0, 10.0], &[90.0, 90.0, 60.0]);
        assert!((edges[0] - 10.0).abs() < 1e-9);
        assert!((edges[3] - 5.0).abs() < 1e-9);
        assert!((edges[4] - 5.0 * 3.0_f64.sqrt()).abs() < 1e-9);
        assert!((edges[8] - 10.0).abs() < 1e-9);
    }
}
