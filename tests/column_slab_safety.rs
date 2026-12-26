//! Slab fills match a full-frame read, and a bad size or header does not write.

use readcon_core::column_read::{
    SectionFlags, Slabs, fill_bytes, fill_bytes_threaded, fill_path, fill_path_threaded,
    fill_stock_in_place, fill_union_in_place, layout_bytes, layout_indexed, layout_path,
    paint_stock_reader, union_section_flags,
};
use readcon_core::error::ParseError;
use readcon_core::iterators::ConFrameIterator;
use readcon_core::types::ConFrame;
use std::path::Path;

const MARK: f64 = 42.0;

fn stock_frame(coord_label: &str, velocity_label: Option<&str>) -> String {
    let mut text = format!(
        "\
seed
{{\"con_spec_version\":2}}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
1
1.0
H
{coord_label}
0.1 -0.2 0.3 0 0
"
    );
    if let Some(label) = velocity_label {
        text.push_str(&format!("\nH\n{label}\n0.1 0.4 -0.5 0 0\n"));
    }
    text
}

fn typed_frames(positions: &str, velocities: &str) -> Vec<u8> {
    let one = format!(
        "\
seed
{{\"con_spec_version\":3,\"units\":{{\"length\":\"angstrom\",\"energy\":\"eV\"}},\"storage_dtypes\":{{\"positions\":\"{positions}\",\"velocities\":\"{velocities}\"}}}}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
1
1.0
H
Coordinates of Component 1
0.1 -0.2 0.3 0 0

H
Velocities of Component 1
0.1 0.4 -0.5 0 0
"
    );
    let mut bytes = one.into_bytes();
    bytes.extend_from_slice(&bytes.clone());
    bytes
}

fn charge_row(row: &str) -> String {
    format!(
        "\
seed
{{\"con_spec_version\":2}}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
1
1.0
H
Coordinates of Component 1
0.1 -0.2 0.3 0 0

H
Charges of Component 1
{row}
"
    )
}

struct Filled {
    positions: Vec<f64>,
    velocities: Vec<f64>,
    forces: Vec<f64>,
    energies: Vec<f64>,
    charges: Vec<f64>,
    spins: Vec<f64>,
    magmoms: Vec<f64>,
}

fn fill_with(
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: Option<(&[usize], usize)>,
) -> Result<Filled, ()> {
    let n3 = n_frames * n_atoms * 3;
    let n1 = n_frames * n_atoms;
    let mut positions = vec![0.0; n3];
    let mut velocities = vec![0.0; n3];
    let mut forces = vec![0.0; n3];
    let mut energies = vec![0.0; n1];
    let mut charges = vec![0.0; n1];
    let mut spins = vec![0.0; n1];
    let mut magmoms = vec![0.0; n3];
    let slabs = Slabs {
        positions: &mut positions,
        velocities: sections.velocities.then_some(velocities.as_mut_slice()),
        forces: sections.forces.then_some(forces.as_mut_slice()),
        energies: sections.energies.then_some(energies.as_mut_slice()),
        charges: sections.charges.then_some(charges.as_mut_slice()),
        spins: sections.spins.then_some(spins.as_mut_slice()),
        magmoms: sections.magmoms.then_some(magmoms.as_mut_slice()),
        displacements: None,
        spreads: None,
    };
    let filled = match threads {
        None => fill_bytes(bytes, n_frames, n_atoms, sections, slabs),
        Some((offsets, end)) => {
            fill_bytes_threaded(bytes, n_frames, n_atoms, sections, 4, offsets, end, slabs)
        }
    };
    filled.map(|_| Filled {
        positions,
        velocities,
        forces,
        energies,
        charges,
        spins,
        magmoms,
    })
}

fn assert_matches(bytes: &[u8]) {
    let layout = layout_bytes(bytes).expect("layout");
    let frames = ConFrameIterator::from_bytes(bytes)
        .collect::<Result<Vec<ConFrame>, _>>()
        .expect("frames");
    assert_eq!(frames.len(), layout.n_frames);
    let serial = fill_with(
        bytes,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        None,
    )
    .expect("fill_bytes");
    let threaded = fill_with(
        bytes,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        Some((&layout.frame_offsets, layout.frames_end)),
    )
    .expect("fill_bytes_threaded");
    for (index, frame) in frames.iter().enumerate() {
        for atom in 0..layout.n_atoms {
            let at3 = (index * layout.n_atoms + atom) * 3;
            let at1 = index * layout.n_atoms + atom;
            let xyz = frame.xyz_at(atom);
            assert_eq!(serial.positions[at3..at3 + 3], xyz);
            assert_eq!(threaded.positions[at3..at3 + 3], xyz);
            if layout.sections.velocities {
                let vel = frame.velocities.as_f64_row(atom);
                assert_eq!(serial.velocities[at3..at3 + 3], vel);
                assert_eq!(threaded.velocities[at3..at3 + 3], vel);
            }
            if layout.sections.forces {
                let force = frame.forces.as_f64_row(atom);
                assert_eq!(serial.forces[at3..at3 + 3], force);
                assert_eq!(threaded.forces[at3..at3 + 3], force);
            }
            if layout.sections.energies {
                let value = frame.atom_energies.get_f64(atom);
                assert_eq!(serial.energies[at1], value);
                assert_eq!(threaded.energies[at1], value);
            }
            if layout.sections.charges {
                let value = frame.charges.get_f64(atom);
                assert_eq!(serial.charges[at1], value);
                assert_eq!(threaded.charges[at1], value);
            }
            if layout.sections.spins {
                let value = frame.spins.get_f64(atom);
                assert_eq!(serial.spins[at1], value);
                assert_eq!(threaded.spins[at1], value);
            }
            if layout.sections.magmoms {
                let row = frame.magmoms.as_f64_row(atom);
                assert_eq!(serial.magmoms[at3..at3 + 3], row);
                assert_eq!(threaded.magmoms[at3..at3 + 3], row);
            }
        }
    }
}

fn path_of(bytes: &[u8], name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("scratch");
    let path = dir.path().join(format!("{name}.con"));
    std::fs::write(&path, bytes).expect("write");
    (dir, path)
}

fn assert_paths(bytes: &[u8]) {
    let layout = layout_bytes(bytes).expect("layout");
    let (_scratch, path) = path_of(bytes, "slab");
    let n3 = layout.n_frames * layout.n_atoms * 3;
    let mut positions = vec![0.0; n3];
    let mut velocities = vec![0.0; n3];
    let mut forces = vec![0.0; n3];
    let mut charges = vec![0.0; layout.n_frames * layout.n_atoms];
    let mut spins = vec![0.0; layout.n_frames * layout.n_atoms];
    let mut magmoms = vec![0.0; n3];
    let sections = layout.sections;
    fill_path(
        &path,
        layout.n_frames,
        layout.n_atoms,
        sections,
        Slabs {
            positions: &mut positions,
            velocities: sections.velocities.then_some(velocities.as_mut_slice()),
            forces: sections.forces.then_some(forces.as_mut_slice()),
            energies: None,
            charges: sections.charges.then_some(charges.as_mut_slice()),
            spins: sections.spins.then_some(spins.as_mut_slice()),
            magmoms: sections.magmoms.then_some(magmoms.as_mut_slice()),
            displacements: None,
            spreads: None,
        },
    )
    .expect("fill_path");
    let from_bytes = fill_with(bytes, layout.n_frames, layout.n_atoms, sections, None).unwrap();
    assert_eq!(positions, from_bytes.positions);
    if sections.velocities {
        assert_eq!(velocities, from_bytes.velocities);
    }
    if sections.forces {
        assert_eq!(forces, from_bytes.forces);
    }
    if sections.charges {
        assert_eq!(charges, from_bytes.charges);
    }
    if sections.spins {
        assert_eq!(spins, from_bytes.spins);
    }
    if sections.magmoms {
        assert_eq!(magmoms, from_bytes.magmoms);
    }
    fill_path_threaded(
        &path,
        layout.n_frames,
        layout.n_atoms,
        sections,
        4,
        &layout.frame_offsets,
        layout.frames_end,
        Slabs {
            positions: &mut positions,
            velocities: sections.velocities.then_some(velocities.as_mut_slice()),
            forces: sections.forces.then_some(forces.as_mut_slice()),
            energies: None,
            charges: sections.charges.then_some(charges.as_mut_slice()),
            spins: sections.spins.then_some(spins.as_mut_slice()),
            magmoms: sections.magmoms.then_some(magmoms.as_mut_slice()),
            displacements: None,
            spreads: None,
        },
    )
    .expect("fill_path_threaded");
    assert_eq!(positions, from_bytes.positions);
    if sections.velocities {
        assert_eq!(velocities, from_bytes.velocities);
    }
    if sections.forces {
        assert_eq!(forces, from_bytes.forces);
    }
    if sections.charges {
        assert_eq!(charges, from_bytes.charges);
    }
    if sections.spins {
        assert_eq!(spins, from_bytes.spins);
    }
    if sections.magmoms {
        assert_eq!(magmoms, from_bytes.magmoms);
    }
}

fn untouched(bytes: &[u8], n_frames: usize, short: bool) {
    let layout = layout_bytes(bytes).expect("layout");
    let n_atoms = layout.n_atoms;
    let full = n_frames * n_atoms * 3;
    let len = if short { full.saturating_sub(1) } else { full };
    let mut positions = vec![MARK; len];
    let sections = SectionFlags::default();
    assert!(fill_bytes(bytes, n_frames, n_atoms, sections, bare(&mut positions)).is_err());
    assert!(positions.iter().all(|value| *value == MARK));
    assert!(
        fill_bytes_threaded(
            bytes,
            n_frames,
            n_atoms,
            sections,
            4,
            &layout.frame_offsets,
            layout.frames_end,
            bare(&mut positions),
        )
        .is_err()
    );
    assert!(positions.iter().all(|value| *value == MARK));
    let (_scratch, path) = path_of(bytes, "refuse");
    assert!(
        fill_path(
            Path::new(&path),
            n_frames,
            n_atoms,
            sections,
            bare(&mut positions)
        )
        .is_err()
    );
    assert!(positions.iter().all(|value| *value == MARK));
    assert!(
        fill_path_threaded(
            &path,
            n_frames,
            n_atoms,
            sections,
            4,
            &layout.frame_offsets,
            layout.frames_end,
            bare(&mut positions),
        )
        .is_err()
    );
    assert!(positions.iter().all(|value| *value == MARK));
}

fn bare(positions: &mut [f64]) -> Slabs<'_> {
    Slabs {
        positions,
        velocities: None,
        forces: None,
        energies: None,
        charges: None,
        spins: None,
        magmoms: None,
        displacements: None,
        spreads: None,
    }
}

fn reader_rejects(bytes: &[u8]) {
    // A block that is not a legacy velocity block is the next frame, so the
    // error can be on frame 1.
    let err = ConFrameIterator::from_bytes(bytes).any(|frame| frame.is_err());
    assert!(err, "the frame reader accepted a bad header");
}

fn fill_rejects(bytes: &[u8]) {
    let mut positions = vec![MARK; 3];
    let err = fill_bytes(bytes, 1, 1, SectionFlags::default(), bare(&mut positions));
    assert!(err.is_err());
    assert!(positions.iter().all(|value| *value == MARK));
}

#[test]
fn short_slabs_and_extra_frames_do_not_write() {
    let bytes = std::fs::read("resources/test/tiny_cuh2.con").expect("fixture");
    let layout = layout_bytes(&bytes).expect("layout");
    untouched(&bytes, layout.n_frames, true);
    let mut extra = bytes.clone();
    extra.extend_from_slice(&bytes);
    untouched(&extra, 1, false);
    // `paint_stock_reader` is safe. Frame 0 must refuse `n_atoms == 1`
    // before writing the file's 4 atoms into a 3-float slab. That is the
    // second open after a probe recorded a shorter count, plain and gzip.
    assert_short_stock_count_writes_nothing(&bytes);
    assert_wrapping_count_writes_nothing();
    assert_a_displacements_flag_writes_nothing();
}

fn assert_short_stock_count_writes_nothing(bytes: &[u8]) {
    fn refuse(reader: impl std::io::Read, budget: Option<u64>) {
        let mut positions = vec![MARK; 3];
        let mut slabs = bare(&mut positions);
        assert!(
            paint_stock_reader(reader, 1, 1, SectionFlags::default(), &mut slabs, budget).is_err()
        );
        assert!(
            positions.iter().all(|value| *value == MARK),
            "frame 0 wrote past the caller's atom count"
        );
    }
    refuse(
        std::io::Cursor::new(bytes.to_vec()),
        Some(bytes.len() as u64),
    );
    let dir = tempfile::tempdir().expect("temp");
    let plain = dir.path().join("changed.con");
    std::fs::write(&plain, bytes).expect("plain");
    // Probed count was 1. The file at the second open is the 4-atom fixture.
    refuse(
        std::fs::File::open(&plain).expect("reopen"),
        Some(bytes.len() as u64),
    );
    let gz_path = dir.path().join("changed.con.gz");
    {
        let mut enc = readcon_core::compression::gzip_writer(&gz_path).expect("gzip");
        std::io::Write::write_all(&mut enc, bytes).expect("write");
        enc.finish().expect("finish");
    }
    let decoded = readcon_core::compression::open_decoded(&gz_path).expect("decode");
    refuse(decoded, None);
    let layout = layout_bytes(bytes).expect("layout");
    let mut positions = vec![0.0; layout.n_atoms * 3];
    let mut slabs = bare(&mut positions);
    assert!(
        paint_stock_reader(
            std::io::Cursor::new(bytes.to_vec()),
            1,
            layout.n_atoms,
            SectionFlags::default(),
            &mut slabs,
            Some(bytes.len() as u64),
        )
        .is_ok()
    );
}

/// A lone displacements flag is not this path. `&&` would let that flag
/// through and paint the coordinates before the section check refused them.
fn assert_a_displacements_flag_writes_nothing() {
    let bytes = stock_frame("Coordinates of Component 1", None).into_bytes();
    let mut positions = vec![MARK; 3];
    let mut displacements = vec![MARK; 3];
    let sections = SectionFlags {
        displacements: true,
        ..SectionFlags::default()
    };
    let mut slabs = bare(&mut positions);
    slabs.displacements = Some(&mut displacements);
    assert!(
        paint_stock_reader(
            std::io::Cursor::new(bytes),
            1,
            1,
            sections,
            &mut slabs,
            None,
        )
        .is_err()
    );
    assert!(
        positions.iter().all(|value| *value == MARK),
        "a displacements flag painted coordinates"
    );
    assert!(displacements.iter().all(|value| *value == MARK));
}

/// `usize::MAX + 5` wraps to 4. Five good rows would write past a 4-atom slab.
///
/// The next token is the error `read_con` reports. Both in-place fills
/// return before that write, and the caller's floats stay put.
fn assert_wrapping_count_writes_nothing() {
    assert!(
        readcon_core::column_read::count_guards_reject_a_wrap(),
        "a wrapping atom count has to be rejected before a row is written"
    );
    let bytes = b"\
seed
{\"con_spec_version\":2}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
2
18446744073709551615 5
1.0 1.0
Cu
Coordinates of Component 1
0.1 -0.2 0.3 0 0
0.1 -0.2 0.3 0 1
0.1 -0.2 0.3 0 2
0.1 -0.2 0.3 0 3
0.1 -0.2 0.3 0 4
He
";
    let mut iter = ConFrameIterator::from_bytes(bytes);
    let error = iter.next().expect("a frame").expect_err("bad symbol");
    assert_eq!(error.class_name(), "InvalidNumberFormat");
    assert_eq!(
        error.to_string(),
        "invalid number format: invalid float: He"
    );
    assert_eq!(iter.error_line(&error), 17);
    let end = bytes.len();
    let offsets = [0usize];
    let mut positions = vec![MARK; 12];
    assert!(
        fill_stock_in_place(
            bytes,
            1,
            4,
            SectionFlags::default(),
            1,
            &offsets,
            end,
            bare(&mut positions),
        )
        .is_err()
    );
    assert!(positions.iter().all(|value| *value == MARK));
    assert!(
        fill_union_in_place(
            bytes,
            1,
            4,
            SectionFlags::default(),
            1,
            &offsets,
            end,
            bare(&mut positions),
        )
        .is_err()
    );
    assert!(positions.iter().all(|value| *value == MARK));
}

#[test]
fn storage_dtypes_match_the_frame_reader() {
    for (positions, velocities) in [("float32", "float32"), ("int32", "int32")] {
        let bytes = typed_frames(positions, velocities);
        assert_matches(&bytes);
        assert_paths(&bytes);
        let frame = ConFrameIterator::from_bytes(&bytes)
            .next()
            .unwrap()
            .unwrap();
        let xyz = frame.xyz_at(0);
        assert_ne!(xyz[0].to_bits(), 0.1f64.to_bits(), "{positions}");
    }
}

#[test]
fn bad_headers_and_rows_match_the_frame_reader() {
    let cases = [
        stock_frame("Coordinates BOGUS", None),
        stock_frame(
            "Coordinates of Component 1",
            Some("Velocities of Component 9"),
        ),
        stock_frame("Coordinates BOGUS", None).replace('\n', "\r\n"),
        stock_frame(
            "Coordinates of Component 1",
            Some("Velocities of Component 9"),
        )
        .replace('\n', "\r\n"),
        charge_row("0.25"),
        charge_row("0.25 99 0"),
    ];
    for text in cases {
        let bytes = text.into_bytes();
        reader_rejects(&bytes);
        fill_rejects(&bytes);
    }
}

#[test]
fn corpus_sections_match_full_frames() {
    for name in [
        "resources/test/tiny_cuh2_vel_forces.con",
        "resources/test/tiny_cuh2_charges_spins_magmoms.con",
    ] {
        let bytes = std::fs::read(name).unwrap_or_else(|_| panic!("{name}"));
        assert_matches(&bytes);
        assert_paths(&bytes);
        let layout = layout_bytes(&bytes).unwrap();
        if name.ends_with("vel_forces.con") {
            assert!(layout.sections.velocities && layout.sections.forces);
            let filled = fill_with(
                &bytes,
                layout.n_frames,
                layout.n_atoms,
                layout.sections,
                None,
            )
            .unwrap();
            assert_ne!(filled.velocities, filled.forces);
        } else {
            assert!(layout.sections.charges && layout.sections.spins && layout.sections.magmoms);
        }
    }
}

fn two_stock_frames() -> String {
    let one = stock_frame("Coordinates of Component 1", None);
    format!("{one}{one}")
}

fn rewrite_second_row(text: &str, row: &str) -> String {
    let needle = "0.1 -0.2 0.3 0 0\n";
    let first = text.find(needle).expect("first row");
    let second = text[first + needle.len()..]
        .find(needle)
        .expect("second row")
        + first
        + needle.len();
    let mut out = text.to_string();
    out.replace_range(second..second + needle.len(), row);
    out
}

fn assert_untouched(bytes: &[u8], n_frames: usize, n_atoms: usize, sections: SectionFlags) {
    let mut positions = vec![MARK; n_frames * n_atoms * 3];
    assert!(fill_bytes(bytes, n_frames, n_atoms, sections, bare(&mut positions)).is_err());
    assert!(positions.iter().all(|value| *value == MARK));
    assert!(
        fill_bytes_threaded(
            bytes,
            n_frames,
            n_atoms,
            sections,
            4,
            &[],
            0,
            bare(&mut positions),
        )
        .is_err()
    );
    assert!(positions.iter().all(|value| *value == MARK));
}

#[test]
fn a_short_unrequested_slab_is_not_indexed() {
    let one = std::fs::read("resources/test/tiny_cuh2.con").expect("fixture");
    let mut bytes = one.clone();
    bytes.extend_from_slice(&one);
    let layout = layout_bytes(&bytes).expect("layout");
    assert!(layout.n_frames >= 2);
    assert!(!layout.sections.velocities);
    let need = layout.n_frames * layout.n_atoms * 3;
    let mut positions = vec![MARK; need];
    let mut velocities = [MARK];
    let err = fill_bytes(
        &bytes,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        Slabs {
            positions: &mut positions,
            velocities: Some(&mut velocities),
            forces: None,
            energies: None,
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        },
    );
    assert!(err.is_err());
    assert!(positions.iter().all(|value| *value == MARK));
    assert_eq!(velocities[0], MARK);
}

#[test]
fn a_later_frame_failure_leaves_the_slab_untouched() {
    let good = two_stock_frames();
    let layout = layout_bytes(good.as_bytes()).expect("two frames");
    assert_eq!(layout.n_frames, 2);
    let nan = rewrite_second_row(&good, "nan -0.2 0.3 0 0\n");
    let short_row = rewrite_second_row(&good, "0.1 -0.2\n");
    let mut truncated = good.as_bytes().to_vec();
    truncated.truncate(truncated.len().saturating_sub(8));
    let changed = "\
Frame
one
8.0 8.0 4.0
90.0 90.0 90.0
0 0
0 0
1
2
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 0 0
1.0 0.0 0.0 0 1
Frame
two
8.0 8.0 4.0
90.0 90.0 90.0
0 0
0 0
1
1
63.546
Cu
Coordinates of Component 1
2.0 0.0 0.0 0 0
";
    let frames = layout.n_frames;
    let atoms = layout.n_atoms;
    let sections = layout.sections;
    for bytes in [
        nan.into_bytes(),
        short_row.into_bytes(),
        truncated,
        changed.as_bytes().to_vec(),
    ] {
        if let Ok(asked) = layout_bytes(&bytes) {
            assert_untouched(&bytes, asked.n_frames, asked.n_atoms, asked.sections);
        } else {
            assert_untouched(&bytes, frames, atoms, sections);
        }
    }
}

#[test]
fn legal_tails_and_symbol_whitespace_match_the_reader() {
    let frame = stock_frame("Coordinates of Component 1", None);
    for extra in ["\n", "\n\n", "\u{c}", "\r", "\n\r"] {
        let text = format!("{frame}{extra}");
        let bytes = text.into_bytes();
        let layout = layout_bytes(&bytes).unwrap_or_else(|_| panic!("tail {extra:?}"));
        assert_eq!(layout.n_frames, 1, "{extra:?}");
        let mut reader = ConFrameIterator::from_bytes(&bytes);
        assert!(reader.next().unwrap().is_ok(), "{extra:?}");
        assert!(reader.next().is_none(), "{extra:?}");
        assert_matches(&bytes);
    }
    let marked = frame.replacen("\nH\n", "\n\u{a0}H\u{0b}\n", 1);
    let bytes = marked.into_bytes();
    let frame = ConFrameIterator::from_bytes(&bytes)
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(frame.atom_data[0].symbol.as_ref(), "H");
    let layout = layout_bytes(&bytes).expect("symbol layout");
    let mut positions = vec![0.0; layout.n_atoms * 3];
    let columns = fill_bytes(
        &bytes,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        bare(&mut positions),
    )
    .expect("symbol fill");
    assert_eq!(columns.symbol_at(0, 0), "H");
}

#[test]
fn section_mask_and_offset_checks_refuse_before_writing() {
    let bytes = stock_frame(
        "Coordinates of Component 1",
        Some("Velocities of Component 1"),
    )
    .into_bytes();
    let layout = layout_bytes(&bytes).expect("layout");
    assert!(layout.sections.velocities);
    let need = layout.n_frames * layout.n_atoms * 3;
    let mut positions = vec![MARK; need];
    let mut velocities = vec![MARK; need];
    let err = fill_bytes(
        &bytes,
        layout.n_frames,
        layout.n_atoms,
        SectionFlags::default(),
        Slabs {
            positions: &mut positions,
            velocities: Some(&mut velocities),
            forces: None,
            energies: None,
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        },
    );
    assert!(err.is_err());
    assert!(positions.iter().all(|value| *value == MARK));
    assert!(velocities.iter().all(|value| *value == MARK));

    let exact = fill_bytes(
        &bytes,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        Slabs {
            positions: &mut positions,
            velocities: Some(&mut velocities),
            forces: None,
            energies: None,
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        },
    );
    assert!(exact.is_ok());

    let doubled = two_stock_frames();
    let path_bytes = doubled.into_bytes();
    let wide = layout_bytes(&path_bytes).expect("two");
    let (_scratch, path) = path_of(&path_bytes, "offsets");
    let mut wrong = wide.frame_offsets.clone();
    wrong.swap(0, 1);
    let mut held = vec![MARK; wide.n_frames * wide.n_atoms * 3];
    let err = fill_path_threaded(
        &path,
        wide.n_frames,
        wide.n_atoms,
        wide.sections,
        2,
        &wrong,
        wide.frames_end,
        bare(&mut held),
    );
    assert!(err.is_err());
    assert!(held.iter().all(|value| *value == MARK));
    let err = fill_path_threaded(
        &path,
        wide.n_frames,
        wide.n_atoms,
        wide.sections,
        2,
        &wide.frame_offsets,
        wide.frames_end.saturating_add(1),
        bare(&mut held),
    );
    assert!(err.is_err());
    assert!(held.iter().all(|value| *value == MARK));
}

fn frames_of(bytes: &[u8]) -> Result<Vec<ConFrame>, readcon_core::error::ParseError> {
    ConFrameIterator::from_bytes(bytes).collect()
}

fn persistent_frame(id: u64) -> String {
    format!(
        "\
seed
{{\"con_spec_version\":4,\"units\":{{\"length\":\"angstrom\",\"energy\":\"eV\"}},\"sections\":[],\"ids_persistent\":true}}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
1
1.0
H
Coordinates of Component 1
0.0 0.0 0.0 0 {id}
"
    )
}

/// Column read accepts a file exactly when one `ConFrameIterator` does.
fn assert_iterator_verdict(bytes: &[u8]) {
    let iterated = frames_of(bytes);
    let layout = layout_bytes(bytes).expect("layout");
    let n3 = layout.n_frames * layout.n_atoms * 3;
    for threads in [1usize, 2, 8] {
        let mut positions = vec![MARK; n3];
        let got = fill_bytes_threaded(
            bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            threads,
            &layout.frame_offsets,
            layout.frames_end,
            bare(&mut positions),
        );
        match &iterated {
            Ok(frames) => {
                let columns = got.unwrap_or_else(|_| panic!("threads {threads}"));
                assert_eq!(columns.n_frames, frames.len(), "threads {threads}");
                assert_eq!(
                    columns.n_atoms,
                    frames
                        .first()
                        .map(|frame| frame.atom_data.len())
                        .unwrap_or(0)
                );
                for (index, frame) in frames.iter().enumerate() {
                    let header = &columns.headers[columns.header_index[index] as usize];
                    assert_eq!(header.boxl, frame.header.boxl, "threads {threads}");
                    for atom in 0..frame.atom_data.len() {
                        assert_eq!(
                            columns.id_at(index, atom),
                            frame.atom_data[atom].atom_id,
                            "threads {threads}"
                        );
                        let at = (index * columns.n_atoms + atom) * 3;
                        let xyz = frame.xyz_at(atom);
                        assert_eq!(&positions[at..at + 3], &xyz, "threads {threads}");
                    }
                }
            }
            Err(_) => {
                assert!(got.is_err(), "threads {threads}");
                assert!(
                    positions.iter().all(|value| *value == MARK),
                    "threads {threads}"
                );
            }
        }
    }
}

#[test]
fn persistent_ids_follow_the_iterator_at_every_thread_count() {
    let same = persistent_frame(1) + &persistent_frame(1);
    assert!(frames_of(same.as_bytes()).is_ok());
    assert_iterator_verdict(same.as_bytes());

    let changed = persistent_frame(1) + &persistent_frame(2);
    assert!(frames_of(changed.as_bytes()).is_err());
    assert_iterator_verdict(changed.as_bytes());

    let returns = persistent_frame(1) + &persistent_frame(2) + &persistent_frame(1);
    assert!(frames_of(returns.as_bytes()).is_err());
    assert_iterator_verdict(returns.as_bytes());
}

#[test]
fn rectangular_zero_atom_files_match_the_iterator() {
    let full = std::fs::read("resources/conformance/valid/zero_atom.con").expect("zero_atom");
    let eof =
        std::fs::read("resources/conformance/valid/zero_atom_eof.con").expect("zero_atom_eof");
    for (name, bytes) in [("zero_atom", &full), ("zero_atom_eof", &eof)] {
        let once = frames_of(bytes).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(once.len(), 1, "{name}");
        assert!(once[0].atom_data.is_empty(), "{name}");
        assert_iterator_verdict(bytes);
    }
    // The EOF form has no lines 8 and 9, so it can only be the last frame.
    // A repeated frame is the full form twice, and the full form plus the EOF form.
    let mut repeated = full.clone();
    repeated.extend_from_slice(&full);
    let mut ending_at_eof = full.clone();
    ending_at_eof.extend_from_slice(&eof);
    for (name, bytes) in [("repeated", &repeated), ("repeated eof", &ending_at_eof)] {
        let twice = frames_of(bytes).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(twice.len(), 2, "{name}");
        assert!(
            twice.iter().all(|frame| frame.atom_data.is_empty()),
            "{name}"
        );
        assert_iterator_verdict(bytes);
    }
}

/// Both conformance files are one frame of no atoms. `read_coord_columns`
/// is the Rust side of `columns()`, and the slab fill uses that shape.
#[test]
fn zero_atom_files_match_columns() {
    for name in ["zero_atom.con", "zero_atom_eof.con"] {
        let path = Path::new("resources/conformance/valid").join(name);
        let bytes = std::fs::read(&path).unwrap_or_else(|err| panic!("{name}: {err}"));
        let frames = frames_of(&bytes).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(frames.len(), 1, "{name}");
        assert!(frames[0].atom_data.is_empty(), "{name}");
        assert_eq!(frames[0].positions.nrows(), 0, "{name}");

        let columns = readcon_core::iterators::read_coord_columns(&path, Some(1))
            .unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(
            (columns.block.n_frames, columns.block.n_atoms),
            (1, 0),
            "{name}"
        );
        assert!(columns.block.values.is_empty(), "{name}");
        assert!(columns.masses.is_empty(), "{name}");
        assert!(columns.atom_ids.is_empty(), "{name}");
        assert_eq!(columns.cells.len(), 6, "{name}");

        let layout = layout_bytes(&bytes).unwrap_or_else(|_| panic!("layout {name}"));
        assert_eq!((layout.n_frames, layout.n_atoms), (1, 0), "{name}");
        let mut positions = Vec::new();
        let painted = fill_bytes(
            &bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            bare(&mut positions),
        )
        .unwrap_or_else(|_| panic!("fill {name}"));
        assert_eq!((painted.n_frames, painted.n_atoms), (1, 0), "{name}");
        assert_eq!(positions, columns.block.values, "{name}");
        assert!(painted.ids.is_empty(), "{name}");
        let header = &painted.headers[painted.header_index[0] as usize];
        assert_eq!(header.boxl, frames[0].header.boxl, "{name}");
        assert_eq!(header.angles, frames[0].header.angles, "{name}");
        let mut cell = Vec::new();
        cell.extend_from_slice(&header.boxl);
        cell.extend_from_slice(&header.angles);
        assert_eq!(cell, columns.cells, "{name}");

        for threads in [1usize, 2, 8] {
            positions.clear();
            let painted = fill_bytes_threaded(
                &bytes,
                layout.n_frames,
                layout.n_atoms,
                layout.sections,
                threads,
                &layout.frame_offsets,
                layout.frames_end,
                bare(&mut positions),
            )
            .unwrap_or_else(|_| panic!("threads {threads} {name}"));
            assert_eq!((painted.n_frames, painted.n_atoms), (1, 0), "{name}");
            assert!(positions.is_empty(), "{name}");
            assert_eq!(painted.ids.len(), columns.atom_ids.len(), "{name}");
        }
    }
}

fn float32_positions() -> Vec<u8> {
    let one = "\
seed
{\"con_spec_version\":3,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"},\"storage_dtypes\":{\"positions\":\"float32\"}}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
1
1.0
H
Coordinates of Component 1
0.1 -0.2 0.3 0 0
";
    let mut bytes = one.as_bytes().to_vec();
    bytes.extend_from_slice(one.as_bytes());
    bytes
}

/// A full-size velocities slab for a file that has no velocities.
fn extra_velocities_stay(bytes: &[u8], label: &str) {
    let layout = layout_bytes(bytes).unwrap_or_else(|_| panic!("layout {label}"));
    assert!(!layout.sections.velocities, "{label}");
    assert!(layout.n_frames >= 1, "{label}");
    let frames = frames_of(bytes).unwrap_or_else(|err| panic!("{label}: {err}"));
    let n3 = layout.n_frames * layout.n_atoms * 3;
    let n1 = layout.n_frames * layout.n_atoms;
    for threads in [1usize, 2, 8] {
        let mut positions = vec![MARK; n3];
        let mut velocities = vec![MARK; n3];
        let mut forces = vec![MARK; n3];
        let mut energies = vec![MARK; n1];
        let mut charges = vec![MARK; n1];
        let mut spins = vec![MARK; n1];
        let mut magmoms = vec![MARK; n3];
        let mut displacements = vec![MARK; n3];
        let got = fill_bytes_threaded(
            bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            threads,
            &layout.frame_offsets,
            layout.frames_end,
            Slabs {
                positions: &mut positions,
                velocities: Some(&mut velocities),
                forces: layout.sections.forces.then_some(forces.as_mut_slice()),
                energies: layout.sections.energies.then_some(energies.as_mut_slice()),
                charges: layout.sections.charges.then_some(charges.as_mut_slice()),
                spins: layout.sections.spins.then_some(spins.as_mut_slice()),
                magmoms: layout.sections.magmoms.then_some(magmoms.as_mut_slice()),
                displacements: layout
                    .sections
                    .displacements
                    .then_some(displacements.as_mut_slice()),
                spreads: None,
            },
        );
        got.unwrap_or_else(|_| panic!("{label} threads {threads}"));
        assert!(
            velocities.iter().all(|value| *value == MARK),
            "{label} threads {threads}"
        );
        for (index, frame) in frames.iter().enumerate() {
            for atom in 0..layout.n_atoms {
                let at3 = (index * layout.n_atoms + atom) * 3;
                let at1 = index * layout.n_atoms + atom;
                let xyz = frame.xyz_at(atom);
                assert_eq!(&positions[at3..at3 + 3], &xyz, "{label} threads {threads}");
                if layout.sections.forces {
                    let row = frame.forces.as_f64_row(atom);
                    assert_eq!(&forces[at3..at3 + 3], &row, "{label}");
                }
                if layout.sections.displacements {
                    let row = frame.displacements.as_f64_row(atom);
                    assert_eq!(&displacements[at3..at3 + 3], &row, "{label}");
                }
                if layout.sections.charges {
                    assert_eq!(charges[at1], frame.charges.get_f64(atom), "{label}");
                }
                if layout.sections.spins {
                    assert_eq!(spins[at1], frame.spins.get_f64(atom), "{label}");
                }
                if layout.sections.magmoms {
                    let row = frame.magmoms.as_f64_row(atom);
                    assert_eq!(&magmoms[at3..at3 + 3], &row, "{label}");
                }
                if layout.sections.energies {
                    assert_eq!(energies[at1], frame.atom_energies.get_f64(atom), "{label}");
                }
            }
        }
    }
}

#[test]
fn an_unrequested_velocity_slab_is_skipped_on_every_file() {
    let stock = {
        let one = std::fs::read("resources/test/tiny_cuh2.con").expect("stock");
        let mut bytes = one.clone();
        bytes.extend_from_slice(&one);
        bytes
    };
    extra_velocities_stay(&stock, "stock positions");
    extra_velocities_stay(&float32_positions(), "float32 positions");
    extra_velocities_stay(
        &std::fs::read("resources/test/tiny_cuh2_forces.con").expect("forces"),
        "forces",
    );
    extra_velocities_stay(
        &std::fs::read("resources/test/tiny_cuh2_charges_spins_magmoms.con").expect("charges"),
        "charges spins magmoms",
    );
    extra_velocities_stay(
        &std::fs::read("resources/test/tiny_cuh2_displacements.con").expect("displacements"),
        "displacements",
    );
}

fn symbol_frame(symbol: &str) -> String {
    format!(
        "\
seed
{{\"con_spec_version\":2}}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
1
1.0
{symbol}
Coordinates of Component 1
0.1 -0.2 0.3 0 7
"
    )
}

#[test]
fn symbol_identity_is_per_frame_when_the_names_differ() {
    let bytes = (symbol_frame("H") + &symbol_frame("He")).into_bytes();
    let layout = layout_bytes(&bytes).expect("layout");
    assert_eq!(layout.n_frames, 2);
    let n3 = layout.n_frames * layout.n_atoms * 3;
    for threads in [1usize, 2] {
        let mut positions = vec![0.0; n3];
        let columns = fill_bytes_threaded(
            &bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            threads,
            &layout.frame_offsets,
            layout.frames_end,
            bare(&mut positions),
        )
        .unwrap_or_else(|_| panic!("threads {threads}"));
        assert!(!columns.identity_shared, "threads {threads}");
        assert_eq!(columns.symbol_at(0, 0), "H", "threads {threads}");
        assert_eq!(columns.symbol_at(1, 0), "He", "threads {threads}");
    }
}

#[test]
fn energies_occupy_one_f64_per_atom() {
    let one =
        std::fs::read("resources/conformance/valid/energy_matches_rows.con").expect("fixture");
    let mut bytes = one.clone();
    bytes.extend_from_slice(&one);
    let layout = layout_bytes(&bytes).expect("layout");
    assert!(layout.sections.energies);
    let frames = frames_of(&bytes).expect("frames");
    let n3 = layout.n_frames * layout.n_atoms * 3;
    let n1 = layout.n_frames * layout.n_atoms;
    let mut positions = vec![MARK; n3];
    let mut energies = vec![MARK; n1];
    fill_bytes(
        &bytes,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        Slabs {
            positions: &mut positions,
            velocities: None,
            forces: None,
            energies: Some(&mut energies),
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        },
    )
    .expect("energies");
    for (index, frame) in frames.iter().enumerate() {
        for atom in 0..layout.n_atoms {
            let at1 = index * layout.n_atoms + atom;
            assert_eq!(energies[at1], frame.atom_energies.get_f64(atom));
        }
    }
}

#[test]
fn a_short_forces_or_displacements_slab_publishes_nothing() {
    for (path, forces) in [
        ("resources/test/tiny_cuh2_forces.con", true),
        ("resources/test/tiny_cuh2_displacements.con", false),
    ] {
        let bytes = std::fs::read(path).expect(path);
        let layout = layout_bytes(&bytes).expect(path);
        let n3 = layout.n_frames * layout.n_atoms * 3;
        let mut positions = vec![MARK; n3];
        let mut short = [MARK];
        let err = if forces {
            fill_bytes(
                &bytes,
                layout.n_frames,
                layout.n_atoms,
                layout.sections,
                Slabs {
                    positions: &mut positions,
                    velocities: None,
                    forces: Some(&mut short),
                    energies: None,
                    charges: None,
                    spins: None,
                    magmoms: None,
                    displacements: None,
                    spreads: None,
                },
            )
        } else {
            fill_bytes(
                &bytes,
                layout.n_frames,
                layout.n_atoms,
                layout.sections,
                Slabs {
                    positions: &mut positions,
                    velocities: None,
                    forces: None,
                    energies: None,
                    charges: None,
                    spins: None,
                    magmoms: None,
                    displacements: Some(&mut short),
                    spreads: None,
                },
            )
        };
        assert!(err.is_err(), "{path}");
        assert!(positions.iter().all(|value| *value == MARK), "{path}");
        assert_eq!(short[0], MARK, "{path}");
    }
}

/// One atom, mass `1.00`, no velocity block. 114 bytes.
fn con_114() -> Vec<u8> {
    let bytes = b"\
seed
{\"con_spec_version\":2}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
1
1.00
H
Coordinates of Component 1
0.1 -0.2 0.3 0 0
";
    assert_eq!(bytes.len(), 114);
    bytes.to_vec()
}

/// One atom plus a velocity block. 159 bytes.
fn convel_159() -> Vec<u8> {
    let bytes = stock_frame(
        "Coordinates of Component 1",
        Some("Velocities of Component 1"),
    )
    .into_bytes();
    assert_eq!(bytes.len(), 159, "{}", String::from_utf8_lossy(&bytes));
    bytes
}

fn with_tail(frame: &[u8], times: usize, tail: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(frame.len() * times + tail.len());
    for _ in 0..times {
        bytes.extend_from_slice(frame);
    }
    bytes.extend_from_slice(tail);
    bytes
}

fn positions_of(frames: &[ConFrame]) -> Vec<f64> {
    let mut values = Vec::new();
    for frame in frames {
        for atom in 0..frame.atom_data.len() {
            let xyz = frame.xyz_at(atom);
            values.extend_from_slice(&xyz);
        }
    }
    values
}

fn with_velocities<'a>(positions: &'a mut [f64], velocities: Option<&'a mut [f64]>) -> Slabs<'a> {
    Slabs {
        positions,
        velocities,
        forces: None,
        energies: None,
        charges: None,
        spins: None,
        magmoms: None,
        displacements: None,
        spreads: None,
    }
}

fn fill_all(bytes: &[u8], frames: &[ConFrame]) {
    let expect = positions_of(frames);
    let layout = layout_bytes(bytes).expect("layout_bytes");
    let n3 = layout.n_frames * layout.n_atoms * 3;
    assert_eq!(expect.len(), n3);
    let mut positions = vec![MARK; n3];
    let mut velocities = layout.sections.velocities.then(|| vec![MARK; n3]);
    let check = |positions: &[f64], velocities: &Option<Vec<f64>>| {
        assert_eq!(positions, &expect);
        let Some(values) = velocities else {
            return;
        };
        let mut at = 0usize;
        for frame in frames {
            for atom in 0..frame.atom_data.len() {
                let row = frame.velocities.as_f64_row(atom);
                assert_eq!(&values[at..at + 3], &row);
                at += 3;
            }
        }
    };
    fill_bytes(
        bytes,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        with_velocities(&mut positions, velocities.as_deref_mut()),
    )
    .expect("fill_bytes");
    check(&positions, &velocities);
    for threads in [1usize, 2, 8] {
        positions.fill(MARK);
        if let Some(values) = velocities.as_mut() {
            values.fill(MARK);
        }
        fill_bytes_threaded(
            bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            threads,
            &layout.frame_offsets,
            layout.frames_end,
            with_velocities(&mut positions, velocities.as_deref_mut()),
        )
        .expect("fill_bytes_threaded");
        check(&positions, &velocities);
    }
    let (_dir, path) = path_of(bytes, "tail");
    positions.fill(MARK);
    if let Some(values) = velocities.as_mut() {
        values.fill(MARK);
    }
    fill_path(
        &path,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        with_velocities(&mut positions, velocities.as_deref_mut()),
    )
    .expect("fill_path");
    check(&positions, &velocities);
    positions.fill(MARK);
    if let Some(values) = velocities.as_mut() {
        values.fill(MARK);
    }
    fill_path_threaded(
        &path,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        2,
        &layout.frame_offsets,
        layout.frames_end,
        with_velocities(&mut positions, velocities.as_deref_mut()),
    )
    .expect("fill_path_threaded");
    check(&positions, &velocities);
    let from_path = layout_path(&path).expect("layout_path");
    assert_eq!(from_path.n_frames, layout.n_frames);
    assert_eq!(from_path.n_bytes, bytes.len() as u64);
}

fn refuse_all(bytes: &[u8]) {
    assert!(layout_bytes(bytes).is_err());
    for threads in [1usize, 2, 8] {
        assert!(
            layout_indexed(bytes, threads).is_err(),
            "layout_indexed threads {threads} accepted a file the reader rejects"
        );
    }
    let mut positions = [MARK; 3];
    let sections = SectionFlags::default();
    let err = fill_bytes(
        bytes,
        1,
        1,
        sections,
        Slabs {
            positions: &mut positions,
            velocities: None,
            forces: None,
            energies: None,
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        },
    );
    assert!(err.is_err());
    assert_eq!(positions, [MARK; 3]);
    let err = fill_bytes_threaded(
        bytes,
        1,
        1,
        sections,
        8,
        &[0],
        bytes.len(),
        Slabs {
            positions: &mut positions,
            velocities: None,
            forces: None,
            energies: None,
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        },
    );
    assert!(err.is_err());
    assert_eq!(positions, [MARK; 3]);
    let (_dir, path) = path_of(bytes, "bad-tail");
    let err = fill_path(
        &path,
        1,
        1,
        sections,
        Slabs {
            positions: &mut positions,
            velocities: None,
            forces: None,
            energies: None,
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        },
    );
    assert!(err.is_err());
    assert_eq!(positions, [MARK; 3]);
    let err = fill_path_threaded(
        &path,
        1,
        1,
        sections,
        2,
        &[0],
        bytes.len(),
        Slabs {
            positions: &mut positions,
            velocities: None,
            forces: None,
            energies: None,
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        },
    );
    assert!(err.is_err());
    assert_eq!(positions, [MARK; 3]);
    assert!(layout_path(&path).is_err());
}

/// VT, NBSP, and NEL are whitespace for `str::trim` and not for
/// `u8::is_ascii_whitespace`. Replacing the tail check with the ASCII
/// predicate makes the column reader reject a file the iterator accepts.
#[test]
fn unicode_whitespace_tails_match_the_frame_reader() {
    let con = con_114();
    let vel = convel_159();
    let tails: [&[u8]; 3] = [b"\x0b", b"\xc2\xa0", b"\xc2\x85"];
    let bases = [(&con[..], 1usize), (&vel[..], 1), (&vel[..], 2)];
    for (frame, times) in bases {
        for tail in tails {
            let bytes = with_tail(frame, times, tail);
            let frames = ConFrameIterator::from_bytes(&bytes)
                .collect::<Result<Vec<_>, _>>()
                .unwrap_or_else(|err| {
                    panic!("reader rejected {times} frame(s) + {tail:02x?}: {err}")
                });
            assert_eq!(frames.len(), times);
            for threads in [1usize, 2, 8] {
                let indexed = layout_indexed(&bytes, threads).unwrap_or_else(|_| {
                    panic!("layout_indexed rejected {times} frame(s) + {tail:02x?}")
                });
                assert_eq!(indexed.n_frames, frames.len(), "{tail:02x?}");
            }
            fill_all(&bytes, &frames);
        }
    }
}

/// One 113-byte frame plus `0A 0B` is 115 bytes. The scan sees two starts.
/// The iterator returns `IncompleteHeader`, and so does `layout_indexed`.
#[test]
fn layout_indexed_rejects_the_vertical_tab_the_reader_rejects() {
    let frame = stock_frame("Coordinates of Component 1", None).into_bytes();
    assert_eq!(frame.len(), 113);
    let bytes = with_tail(&frame, 1, b"\n\x0b");
    assert_eq!(bytes.len(), 115);
    let mut reader = ConFrameIterator::from_bytes(&bytes);
    assert!(reader.next().expect("first frame").is_ok());
    let err = reader
        .next()
        .expect("reader treats 0A 0B as a finished file")
        .expect_err("reader accepts one frame plus 0A 0B");
    assert!(
        matches!(err, ParseError::IncompleteHeader),
        "reader error was {err:?}"
    );
    refuse_all(&bytes);
}

#[test]
fn layout_path_counts_decoded_gzip_bytes() {
    let bytes = con_114();
    let dir = tempfile::tempdir().expect("scratch");
    let plain = dir.path().join("plain.con");
    std::fs::write(&plain, &bytes).expect("write");
    let gz = dir.path().join("plain.con.gz");
    {
        use std::io::Write;
        let mut enc = readcon_core::compression::gzip_writer(&gz).expect("gzip");
        enc.write_all(&bytes).expect("gzip body");
        enc.finish().expect("gzip finish");
    }
    let gz_len = std::fs::metadata(&gz).expect("gz meta").len();
    assert_ne!(gz_len, bytes.len() as u64);
    let plain_layout = layout_path(&plain).expect("plain");
    let gz_layout = layout_path(&gz).expect("gzip");
    assert_eq!(plain_layout.n_bytes, bytes.len() as u64);
    assert_eq!(gz_layout.n_bytes, bytes.len() as u64);
    assert_eq!(gz_layout.n_frames, plain_layout.n_frames);
}

const SECTION_ORDER: [&str; 8] = [
    "charges",
    "spins",
    "energies",
    "magmoms",
    "displacements",
    "spreads",
    "velocities",
    "forces",
];

fn scalar_of(name: &str, atom: usize) -> f64 {
    let pair = match name {
        "charges" => [-0.25, 0.0],
        "spins" => [1.5, -2.0],
        "energies" => [-3.25, 4.5],
        _ => panic!("not a scalar section: {name}"),
    };
    pair[atom]
}

fn vector_of(name: &str, atom: usize) -> [f64; 3] {
    let row = match name {
        "velocities" => [0.4, 0.5, 0.6],
        "forces" => [-0.7, 0.8, -0.9],
        "magmoms" => [0.25, -0.5, 0.75],
        "displacements" => [1.25, 0.0, -1.5],
        "spreads" => [0.0, 0.125, 0.375],
        _ => panic!("not a vector section: {name}"),
    };
    if atom == 0 {
        row
    } else {
        [row[0] + 1.0, row[1] + 1.0, row[2] + 1.0]
    }
}

fn section_label(name: &str) -> &'static str {
    match name {
        "charges" => "Charges of Component 1",
        "spins" => "Spins of Component 1",
        "energies" => "Energies of Component 1",
        "magmoms" => "Magmoms of Component 1",
        "displacements" => "Displacements of Component 1",
        "spreads" => "Spreads of Component 1",
        "velocities" => "Velocities of Component 1",
        "forces" => "Forces of Component 1",
        _ => panic!("unknown section {name}"),
    }
}

fn is_scalar_section(name: &str) -> bool {
    matches!(name, "charges" | "spins" | "energies")
}

fn pack_order(order: &[&str]) -> u32 {
    let mut packed = 0u32;
    for name in order {
        let index = SECTION_ORDER
            .iter()
            .position(|section| section == name)
            .unwrap_or_else(|| panic!("unknown section {name}"));
        packed = packed * 8 + index as u32;
    }
    packed
}

fn ordered_frame(order: &[&str]) -> String {
    let listed = order
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(",");
    let mut text = format!(
        "\
seed
{{\"con_spec_version\":2,\"sections\":[{listed}]}}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
2
1.0
H
Coordinates of Component 1
0.1 -0.2 0.3 0 0
0.4 -0.5 0.6 0 1
"
    );
    for name in order {
        text.push('\n');
        text.push_str("H\n");
        text.push_str(section_label(name));
        text.push('\n');
        for atom in 0..2 {
            if is_scalar_section(name) {
                text.push_str(&format!("{} 0 {atom}\n", scalar_of(name, atom)));
            } else {
                let row = vector_of(name, atom);
                text.push_str(&format!("{} {} {} 0 {atom}\n", row[0], row[1], row[2]));
            }
        }
    }
    text
}

fn assert_frame_literals(frame: &ConFrame, order: &[&str]) {
    for (atom, got) in frame.atom_data[..2].iter().enumerate() {
        assert_eq!(
            got.charge(),
            Some(scalar_of("charges", atom)),
            "{order:?} atom {atom}"
        );
        assert_eq!(
            got.spin(),
            Some(scalar_of("spins", atom)),
            "{order:?} atom {atom}"
        );
        assert_eq!(
            got.energy(),
            Some(scalar_of("energies", atom)),
            "{order:?} atom {atom}"
        );
        assert_eq!(
            got.magmom(),
            Some(vector_of("magmoms", atom)),
            "{order:?} atom {atom}"
        );
        assert_eq!(
            got.displacement(),
            Some(vector_of("displacements", atom)),
            "{order:?} atom {atom}"
        );
        assert_eq!(
            got.spread(),
            Some(vector_of("spreads", atom)),
            "{order:?} atom {atom}"
        );
        assert_eq!(
            got.velocity(),
            Some(vector_of("velocities", atom)),
            "{order:?} atom {atom}"
        );
        assert_eq!(
            got.force(),
            Some(vector_of("forces", atom)),
            "{order:?} atom {atom}"
        );
    }
    assert_eq!(frame.charges.len(), 2, "{order:?}");
    assert_eq!(frame.spins.len(), 2, "{order:?}");
    assert_eq!(frame.atom_energies.len(), 2, "{order:?}");
    assert_eq!(frame.magmoms.nrows(), 2, "{order:?}");
    assert_eq!(frame.displacements.nrows(), 2, "{order:?}");
    assert_eq!(frame.spreads.nrows(), 2, "{order:?}");
    assert_eq!(frame.velocities.nrows(), 2, "{order:?}");
    assert_eq!(frame.forces.nrows(), 2, "{order:?}");
    for atom in 0..2 {
        assert_eq!(frame.charges.get_f64(atom), scalar_of("charges", atom));
        assert_eq!(frame.spins.get_f64(atom), scalar_of("spins", atom));
        assert_eq!(
            frame.atom_energies.get_f64(atom),
            scalar_of("energies", atom)
        );
        assert_eq!(frame.magmoms.as_f64_row(atom), vector_of("magmoms", atom));
        assert_eq!(
            frame.displacements.as_f64_row(atom),
            vector_of("displacements", atom)
        );
        assert_eq!(frame.spreads.as_f64_row(atom), vector_of("spreads", atom));
        assert_eq!(
            frame.velocities.as_f64_row(atom),
            vector_of("velocities", atom)
        );
        assert_eq!(frame.forces.as_f64_row(atom), vector_of("forces", atom));
    }
}

fn row_pair(name: &str) -> [f64; 6] {
    let first = vector_of(name, 0);
    let second = vector_of(name, 1);
    [
        first[0], first[1], first[2], second[0], second[1], second[2],
    ]
}

fn fill_literals(bytes: &[u8], order: &[&str], threads: Option<(&[usize], usize)>) {
    let flags = SectionFlags {
        velocities: true,
        forces: true,
        energies: true,
        charges: true,
        spins: true,
        magmoms: true,
        displacements: true,
        spreads: true,
    };
    let mut positions = vec![MARK; 6];
    let mut velocities = vec![MARK; 6];
    let mut forces = vec![MARK; 6];
    let mut energies = vec![MARK; 2];
    let mut charges = vec![MARK; 2];
    let mut spins = vec![MARK; 2];
    let mut magmoms = vec![MARK; 6];
    let mut displacements = vec![MARK; 6];
    let mut spreads = vec![MARK; 6];
    let slabs = Slabs {
        positions: &mut positions,
        velocities: Some(&mut velocities),
        forces: Some(&mut forces),
        energies: Some(&mut energies),
        charges: Some(&mut charges),
        spins: Some(&mut spins),
        magmoms: Some(&mut magmoms),
        displacements: Some(&mut displacements),
        spreads: Some(&mut spreads),
    };
    let filled = match threads {
        None => fill_bytes(bytes, 1, 2, flags, slabs),
        Some((offsets, end)) => fill_bytes_threaded(bytes, 1, 2, flags, 4, offsets, end, slabs),
    };
    filled.unwrap_or_else(|err| panic!("fill {order:?}: {err:?}"));
    assert_eq!(
        charges,
        [scalar_of("charges", 0), scalar_of("charges", 1)],
        "{order:?}"
    );
    assert_eq!(
        spins,
        [scalar_of("spins", 0), scalar_of("spins", 1)],
        "{order:?}"
    );
    assert_eq!(
        energies,
        [scalar_of("energies", 0), scalar_of("energies", 1)],
        "{order:?}"
    );
    assert_eq!(velocities, row_pair("velocities"), "{order:?}");
    assert_eq!(forces, row_pair("forces"), "{order:?}");
    assert_eq!(magmoms, row_pair("magmoms"), "{order:?}");
    assert_eq!(displacements, row_pair("displacements"), "{order:?}");
    assert_eq!(spreads, row_pair("spreads"), "{order:?}");
    assert_eq!(positions[0], 0.1, "{order:?}");
    assert_eq!(positions[3], 0.4, "{order:?}");
}

fn each_section_order(mut visit: impl FnMut(&[&str])) {
    let mut names = SECTION_ORDER;
    fn heap(k: usize, names: &mut [&str], visit: &mut impl FnMut(&[&str])) {
        if k == 1 {
            visit(names);
            return;
        }
        heap(k - 1, names, visit);
        for i in 0..k - 1 {
            if k.is_multiple_of(2) {
                names.swap(i, k - 1);
            } else {
                names.swap(0, k - 1);
            }
            heap(k - 1, names, visit);
        }
    }
    heap(names.len(), &mut names, &mut visit);
}

/// Every order of the eight declared sections keeps the file's values.
///
/// A scalar section written before velocities or forces used to come back
/// as zero: the motion column dropped the atom tail, then the declared
/// section was packed with `unwrap_or(0.0)`. Atom 1's charge is a real
/// `0.0`, so a missing section is not what this file stores.
#[test]
fn every_declared_section_order_keeps_the_file_value() {
    let mut seen = std::collections::HashSet::new();
    let mut count = 0u32;
    each_section_order(|order| {
        assert!(seen.insert(pack_order(order)), "duplicate order {order:?}");
        let bytes = ordered_frame(order).into_bytes();
        let mut reader = ConFrameIterator::from_bytes(&bytes);
        let frame = reader
            .next()
            .expect("one frame")
            .unwrap_or_else(|err| panic!("parse {order:?}: {err}"));
        assert!(reader.next().is_none(), "{order:?}");
        assert_frame_literals(&frame, order);
        fill_literals(&bytes, order, None);
        if count.is_multiple_of(4096) {
            let layout =
                layout_bytes(&bytes).unwrap_or_else(|err| panic!("layout {order:?}: {err:?}"));
            fill_literals(
                &bytes,
                order,
                Some((&layout.frame_offsets, layout.frames_end)),
            );
        }
        count += 1;
    });
    assert_eq!(count, 40_320);
    assert_eq!(seen.len(), 40_320);
}

fn tile_label(name: &str) -> &'static str {
    match name {
        "charges" => "Charges of Component 1",
        "spins" => "Spins of Component 1",
        "magmoms" => "Magmoms of Component 1",
        "velocities" => "Velocities of Component 1",
        "forces" => "Forces of Component 1",
        "energies" => "Energies of Component 1",
        "displacements" => "Displacements of Component 1",
        "spreads" => "Spreads of Component 1",
        _ => panic!("unknown section {name}"),
    }
}

fn tile_rows(name: &str) -> (&'static str, &'static str) {
    match name {
        "charges" => ("-0.25 0 0", "0.0 0 1"),
        "spins" => ("1.5 0 0", "-2.0 0 1"),
        "magmoms" => ("0.25 -0.5 0.75 0 0", "1.25 0.5 1.75 0 1"),
        "velocities" => ("0.4 0.5 0.6 0 0", "1.4 1.5 1.6 0 1"),
        "forces" => ("-0.7 0.8 -0.9 0 0", "0.3 1.8 0.1 0 1"),
        "energies" => ("-3.25 0 0", "2.0 0 1"),
        "displacements" => ("1.25 0.0 -1.5 0 0", "0.5 0.25 -0.5 0 1"),
        "spreads" => ("0.0 0.125 0.375 0 0", "0.25 0.0 0.125 0 1"),
        _ => panic!("unknown section {name}"),
    }
}

/// One frame, then `copies` identical copies. `paint_tile` is the path
/// that copies a parsed frame into every slab of a byte-identical file.
fn tile_bytes(section: &str, motion: &str, copies: usize) -> Vec<u8> {
    let (row0, row1) = tile_rows(section);
    let (motion0, motion1) = tile_rows(motion);
    let one = format!(
        "\
seed
{{\"con_spec_version\":2,\"sections\":[\"{section}\",\"{motion}\"]}}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
2
1.0
H
Coordinates of Component 1
0.1 -0.2 0.3 0 0
1.1 -0.2 0.3 0 1

H
{}
{row0}
{row1}

H
{}
{motion0}
{motion1}
",
        tile_label(section),
        tile_label(motion),
    );
    let mut bytes = Vec::with_capacity(one.len().saturating_mul(copies));
    for _ in 0..copies {
        bytes.extend_from_slice(one.as_bytes());
    }
    bytes
}

fn xyz_at(values: &[f64], n_atoms: usize, frame: usize, atom: usize) -> [f64; 3] {
    let at = (frame * n_atoms + atom) * 3;
    [values[at], values[at + 1], values[at + 2]]
}

fn assert_repeated_tile(section: &str, motion: &str, copies: usize, threads: usize) {
    let bytes = tile_bytes(section, motion, copies);
    let name = format!("{section}+{motion} x{copies}");
    if section == "charges" && motion == "velocities" && copies == 4 {
        assert_eq!(bytes.len(), 1084, "{name}");
    }
    if section == "magmoms" && copies == 170 {
        assert_eq!(bytes.len(), 49_300, "{name}");
        assert!(bytes.len() > 48 * 1024, "{name}");
    }
    let frames: Vec<ConFrame> = ConFrameIterator::from_bytes(&bytes)
        .map(|item| item.unwrap_or_else(|err| panic!("{name}: {err}")))
        .collect();
    assert_eq!(frames.len(), copies, "{name}");
    let layout = layout_bytes(&bytes).unwrap_or_else(|err| panic!("{name}: {err:?}"));
    assert_eq!(layout.n_frames, copies, "{name}");
    assert_eq!(layout.n_atoms, 2, "{name}");
    let n_frames = layout.n_frames;
    let n_atoms = layout.n_atoms;
    let sections = layout.sections;
    let n3 = n_frames * n_atoms * 3;
    let n1 = n_frames * n_atoms;
    // Same initial value as `column_slabs_from_path`: a missing copy stays 0.
    let mut positions = vec![0.0; n3];
    let mut velocities = sections.velocities.then(|| vec![0.0; n3]);
    let mut forces = sections.forces.then(|| vec![0.0; n3]);
    let mut charges = sections.charges.then(|| vec![0.0; n1]);
    let mut spins = sections.spins.then(|| vec![0.0; n1]);
    let mut magmoms = sections.magmoms.then(|| vec![0.0; n3]);
    let mut energies = sections.energies.then(|| vec![0.0; n1]);
    let mut displacements = sections.displacements.then(|| vec![0.0; n3]);
    let mut spreads = sections.spreads.then(|| vec![0.0; n3]);
    let filled = {
        let slabs = Slabs {
            positions: &mut positions,
            velocities: velocities.as_deref_mut(),
            forces: forces.as_deref_mut(),
            energies: energies.as_deref_mut(),
            charges: charges.as_deref_mut(),
            spins: spins.as_deref_mut(),
            magmoms: magmoms.as_deref_mut(),
            displacements: displacements.as_deref_mut(),
            spreads: spreads.as_deref_mut(),
        };
        if threads >= 2 {
            fill_bytes_threaded(
                &bytes,
                n_frames,
                n_atoms,
                sections,
                threads,
                &layout.frame_offsets,
                layout.frames_end,
                slabs,
            )
        } else {
            fill_bytes(&bytes, n_frames, n_atoms, sections, slabs)
        }
    };
    filled.unwrap_or_else(|err| panic!("{name} threads {threads}: {err:?}"));
    for (frame_index, frame) in frames.iter().enumerate() {
        for (atom_index, atom) in frame.atom_data.iter().enumerate() {
            let at = frame_index * n_atoms + atom_index;
            let where_ = format!("{name} threads {threads} frame {frame_index} atom {atom_index}");
            assert_eq!(
                xyz_at(&positions, n_atoms, frame_index, atom_index),
                frame.xyz_at(atom_index),
                "position {where_}"
            );
            if sections.charges {
                let got = charges.as_ref().expect("charges")[at];
                assert_eq!(atom.charge(), Some(got), "charge {where_}");
            }
            if sections.spins {
                let got = spins.as_ref().expect("spins")[at];
                assert_eq!(atom.spin(), Some(got), "spin {where_}");
            }
            if sections.magmoms {
                let got = xyz_at(
                    magmoms.as_ref().expect("magmoms"),
                    n_atoms,
                    frame_index,
                    atom_index,
                );
                assert_eq!(atom.magmom(), Some(got), "magmom {where_}");
            }
            if sections.velocities {
                let got = xyz_at(
                    velocities.as_ref().expect("velocities"),
                    n_atoms,
                    frame_index,
                    atom_index,
                );
                assert_eq!(atom.velocity(), Some(got), "velocity {where_}");
            }
            if sections.forces {
                let got = xyz_at(
                    forces.as_ref().expect("forces"),
                    n_atoms,
                    frame_index,
                    atom_index,
                );
                assert_eq!(atom.force(), Some(got), "force {where_}");
            }
            if sections.energies {
                let got = energies.as_ref().expect("energies")[at];
                assert_eq!(atom.energy(), Some(got), "energy {where_}");
            }
            if sections.displacements {
                let got = xyz_at(
                    displacements.as_ref().expect("displacements"),
                    n_atoms,
                    frame_index,
                    atom_index,
                );
                assert_eq!(atom.displacement(), Some(got), "displacement {where_}");
            }
            if sections.spreads {
                let got = xyz_at(
                    spreads.as_ref().expect("spreads"),
                    n_atoms,
                    frame_index,
                    atom_index,
                );
                assert_eq!(atom.spread(), Some(got), "spread {where_}");
            }
            if atom_index == 0 {
                match section {
                    "charges" => {
                        assert_eq!(atom.charge(), Some(-0.25), "reader {where_}");
                        assert_eq!(
                            charges.as_ref().expect("charges")[at],
                            -0.25,
                            "slab {where_}"
                        );
                    }
                    "spins" => {
                        assert_eq!(atom.spin(), Some(1.5), "reader {where_}");
                        assert_eq!(spins.as_ref().expect("spins")[at], 1.5, "slab {where_}");
                    }
                    "magmoms" => {
                        assert_eq!(atom.magmom(), Some([0.25, -0.5, 0.75]), "reader {where_}");
                        assert_eq!(
                            xyz_at(
                                magmoms.as_ref().expect("magmoms"),
                                n_atoms,
                                frame_index,
                                atom_index
                            ),
                            [0.25, -0.5, 0.75],
                            "slab {where_}"
                        );
                    }
                    "energies" => {
                        assert_eq!(atom.energy(), Some(-3.25), "reader {where_}");
                        assert_eq!(
                            energies.as_ref().expect("energies")[at],
                            -3.25,
                            "slab {where_}"
                        );
                    }
                    "displacements" => {
                        assert_eq!(
                            atom.displacement(),
                            Some([1.25, 0.0, -1.5]),
                            "reader {where_}"
                        );
                        assert_eq!(
                            xyz_at(
                                displacements.as_ref().expect("displacements"),
                                n_atoms,
                                frame_index,
                                atom_index
                            ),
                            [1.25, 0.0, -1.5],
                            "slab {where_}"
                        );
                    }
                    "spreads" => {
                        assert_eq!(atom.spread(), Some([0.0, 0.125, 0.375]), "reader {where_}");
                        assert_eq!(
                            xyz_at(
                                spreads.as_ref().expect("spreads"),
                                n_atoms,
                                frame_index,
                                atom_index
                            ),
                            [0.0, 0.125, 0.375],
                            "slab {where_}"
                        );
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Identical frames whose scalar section precedes velocities or forces.
///
/// `read_column_slabs` at two or four threads parses one frame and
/// `paint_tile` copies that column into every frame. The slabs start at
/// 0, so dropping the copy returns 0 where the frame reader has the
/// file value.
#[test]
fn repeated_scalar_tiles_match_the_frame_reader() {
    let cases = [
        ("charges", "velocities", 4usize),
        ("charges", "forces", 4),
        ("magmoms", "velocities", 4),
        ("magmoms", "velocities", 170),
        ("spins", "velocities", 4),
        ("energies", "velocities", 4),
        ("displacements", "velocities", 4),
        ("spreads", "forces", 4),
    ];
    for &(section, motion, copies) in &cases {
        for threads in [1usize, 2, 4] {
            assert_repeated_tile(section, motion, copies, threads);
        }
    }
    assert_later_charge_is_not_painted_from_frame_zero();
    assert_fourth_frame_charge_is_not_copied_from_frame_zero();
    assert_middle_copy_charge_is_not_copied_from_frame_zero();
    assert_second_copy_charge_is_not_copied_from_frame_zero();
    assert_omitted_energy_and_spread_rows_stay_zero();
    assert_two_cu_atoms_share_one_symbol();
}

/// Two Cu atoms in one charges section. `intern` is called once per atom.
/// Skipping the table hit leaves `symbols.len() == 2` and `sym_index == [0, 1]`.
fn assert_two_cu_atoms_share_one_symbol() {
    let bytes = b"\
seed
{\"con_spec_version\":2,\"sections\":[\"charges\"]}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
2
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 0 0
0.1 0.0 0.0 0 1

Cu
Charges of Component 1
0.1 0 0
0.2 0 1
";
    let layout = layout_bytes(bytes).expect("two Cu layout");
    assert_eq!(layout.n_atoms, 2);
    assert!(layout.sections.charges);
    let n3 = layout.n_atoms * 3;
    let mut positions = vec![0.0; n3];
    let mut charges = vec![0.0; layout.n_atoms];
    let columns = fill_bytes(
        bytes,
        layout.n_frames,
        layout.n_atoms,
        layout.sections,
        Slabs {
            positions: &mut positions,
            velocities: None,
            forces: None,
            energies: None,
            charges: Some(&mut charges),
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        },
    )
    .expect("two Cu fill");
    assert_eq!(columns.symbols.len(), 1);
    assert_eq!(columns.sym_index, vec![0, 0]);
    assert_eq!(columns.symbol_at(0, 0), "Cu");
    assert_eq!(columns.symbol_at(0, 1), "Cu");
    assert_eq!(charges, vec![0.1, 0.2]);
}

/// Three charge frames. Copies 0 and 1 match. Copy 2 changes `-0.25` to
/// `-1.25` without changing the byte length. `repeated_span` must not
/// treat that copy as the first frame. Three copies stay on the serial
/// `(1..copies).all` check when the parallel feature is on: that check
/// only hands four or more copies to rayon.
fn assert_later_charge_is_not_painted_from_frame_zero() {
    let mut bytes = tile_bytes("charges", "velocities", 3);
    let needle = b"-0.25";
    let mut found = 0usize;
    let mut index = 0usize;
    while index + needle.len() <= bytes.len() {
        if &bytes[index..index + needle.len()] == needle {
            found += 1;
            if found == 3 {
                bytes[index + 1] = b'1';
                break;
            }
        }
        index += 1;
    }
    assert_eq!(found, 3, "third charge row");
    assert!(bytes.windows(5).any(|row| row == b"-1.25"));
    assert_eq!(bytes.len(), tile_bytes("charges", "velocities", 3).len());
    for threads in [1usize, 2, 4] {
        let layout = layout_bytes(&bytes).expect("layout");
        let n_frames = layout.n_frames;
        let n_atoms = layout.n_atoms;
        let n1 = n_frames * n_atoms;
        let n3 = n1 * 3;
        let mut positions = vec![0.0; n3];
        let mut velocities = vec![0.0; n3];
        let mut charges = vec![0.0; n1];
        let filled = {
            let slabs = Slabs {
                positions: &mut positions,
                velocities: Some(&mut velocities),
                forces: None,
                energies: None,
                charges: Some(&mut charges),
                spins: None,
                magmoms: None,
                displacements: None,
                spreads: None,
            };
            if threads >= 2 {
                fill_bytes_threaded(
                    &bytes,
                    n_frames,
                    n_atoms,
                    layout.sections,
                    threads,
                    &layout.frame_offsets,
                    layout.frames_end,
                    slabs,
                )
            } else {
                fill_bytes(&bytes, n_frames, n_atoms, layout.sections, slabs)
            }
        };
        filled.unwrap_or_else(|err| panic!("later charge threads {threads}: {err:?}"));
        assert_eq!(charges[0], -0.25, "frame 0 threads {threads}");
        assert_eq!(charges[n_atoms], -0.25, "frame 1 threads {threads}");
        assert_eq!(
            charges[2 * n_atoms],
            -1.25,
            "frame 2 threads {threads} painted frame 0"
        );
    }
}

/// Four charge frames. Copies 0, 1, and 2 match. Copy 3 changes `-0.25`
/// to `-1.25` at the same width. With the parallel feature, two or more
/// threads and four or more copies take `(1..copies).into_par_iter().all`.
/// Accepting every copy there paints frame 0 onto frame 3.
fn assert_fourth_frame_charge_is_not_copied_from_frame_zero() {
    let mut bytes = tile_bytes("charges", "velocities", 4);
    let needle = b"-0.25";
    let mut found = 0usize;
    let mut index = 0usize;
    while index + needle.len() <= bytes.len() {
        if &bytes[index..index + needle.len()] == needle {
            found += 1;
            if found == 4 {
                bytes[index + 1] = b'1';
                break;
            }
        }
        index += 1;
    }
    assert_eq!(found, 4, "fourth charge row");
    assert!(bytes.windows(5).any(|row| row == b"-1.25"));
    assert_eq!(bytes.len(), tile_bytes("charges", "velocities", 4).len());
    let frames: Vec<ConFrame> = ConFrameIterator::from_bytes(&bytes)
        .map(|item| item.expect("fourth charge frame"))
        .collect();
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[3].atom_data[0].charge(), Some(-1.25));
    for threads in [1usize, 2, 4] {
        let layout = layout_bytes(&bytes).expect("layout");
        let n_frames = layout.n_frames;
        let n_atoms = layout.n_atoms;
        assert_eq!(n_frames, 4);
        let n1 = n_frames * n_atoms;
        let n3 = n1 * 3;
        let mut positions = vec![0.0; n3];
        let mut velocities = vec![0.0; n3];
        let mut charges = vec![0.0; n1];
        let filled = {
            let slabs = Slabs {
                positions: &mut positions,
                velocities: Some(&mut velocities),
                forces: None,
                energies: None,
                charges: Some(&mut charges),
                spins: None,
                magmoms: None,
                displacements: None,
                spreads: None,
            };
            if threads >= 2 {
                fill_bytes_threaded(
                    &bytes,
                    n_frames,
                    n_atoms,
                    layout.sections,
                    threads,
                    &layout.frame_offsets,
                    layout.frames_end,
                    slabs,
                )
            } else {
                fill_bytes(&bytes, n_frames, n_atoms, layout.sections, slabs)
            }
        };
        filled.unwrap_or_else(|err| panic!("fourth charge threads {threads}: {err:?}"));
        assert_eq!(charges[0], -0.25, "frame 0 threads {threads}");
        assert_eq!(charges[n_atoms], -0.25, "frame 1 threads {threads}");
        assert_eq!(charges[2 * n_atoms], -0.25, "frame 2 threads {threads}");
        let reader = frames[3].atom_data[0].charge().expect("reader charge");
        assert_eq!(
            charges[3 * n_atoms],
            reader,
            "frame 3 threads {threads} painted frame 0"
        );
    }
}

/// Four charge frames. Copies 0, 1, and 3 match. Copy 2, the middle one,
/// changes `-0.25` to `-1.25` at the same width. A span check that looks
/// only at the first repeat and the last copy paints frame 0 there.
fn assert_middle_copy_charge_is_not_copied_from_frame_zero() {
    let mut bytes = tile_bytes("charges", "velocities", 4);
    let needle = b"-0.25";
    let mut found = 0usize;
    let mut index = 0usize;
    while index + needle.len() <= bytes.len() {
        if &bytes[index..index + needle.len()] == needle {
            found += 1;
            if found == 3 {
                bytes[index + 1] = b'1';
                break;
            }
        }
        index += 1;
    }
    assert_eq!(found, 3, "third charge row");
    assert!(bytes.windows(5).any(|row| row == b"-1.25"));
    assert_eq!(bytes.len(), tile_bytes("charges", "velocities", 4).len());
    let frames: Vec<ConFrame> = ConFrameIterator::from_bytes(&bytes)
        .map(|item| item.expect("middle charge frame"))
        .collect();
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[2].atom_data[0].charge(), Some(-1.25));
    assert_eq!(frames[3].atom_data[0].charge(), Some(-0.25));
    for threads in [1usize, 2, 4] {
        let layout = layout_bytes(&bytes).expect("layout");
        let n_frames = layout.n_frames;
        let n_atoms = layout.n_atoms;
        assert_eq!(n_frames, 4);
        let n1 = n_frames * n_atoms;
        let n3 = n1 * 3;
        let mut positions = vec![0.0; n3];
        let mut velocities = vec![0.0; n3];
        let mut charges = vec![0.0; n1];
        let filled = {
            let slabs = Slabs {
                positions: &mut positions,
                velocities: Some(&mut velocities),
                forces: None,
                energies: None,
                charges: Some(&mut charges),
                spins: None,
                magmoms: None,
                displacements: None,
                spreads: None,
            };
            if threads >= 2 {
                fill_bytes_threaded(
                    &bytes,
                    n_frames,
                    n_atoms,
                    layout.sections,
                    threads,
                    &layout.frame_offsets,
                    layout.frames_end,
                    slabs,
                )
            } else {
                fill_bytes(&bytes, n_frames, n_atoms, layout.sections, slabs)
            }
        };
        filled.unwrap_or_else(|err| panic!("middle charge threads {threads}: {err:?}"));
        assert_eq!(charges[0], -0.25, "frame 0 threads {threads}");
        assert_eq!(charges[n_atoms], -0.25, "frame 1 threads {threads}");
        assert_eq!(charges[3 * n_atoms], -0.25, "frame 3 threads {threads}");
        let reader = frames[2].atom_data[0].charge().expect("reader charge");
        assert_eq!(
            charges[2 * n_atoms],
            reader,
            "frame 2 threads {threads} painted frame 0"
        );
    }
}

/// Four charge frames. Copies 0, 2, and 3 match. Copy 1, the second
/// frame, changes `-0.25` to `-1.25` at the same width. With `parallel`,
/// two or more threads and four or more copies take the rayon check.
/// Dropping the early `same(1)` reject and starting that iterator at 2
/// leaves this frame unchecked, and `paint_tile` copies frame 0.
fn assert_second_copy_charge_is_not_copied_from_frame_zero() {
    let mut bytes = tile_bytes("charges", "velocities", 4);
    let needle = b"-0.25";
    let mut found = 0usize;
    let mut index = 0usize;
    while index + needle.len() <= bytes.len() {
        if &bytes[index..index + needle.len()] == needle {
            found += 1;
            if found == 2 {
                bytes[index + 1] = b'1';
                break;
            }
        }
        index += 1;
    }
    assert_eq!(found, 2, "second charge row");
    assert!(bytes.windows(5).any(|row| row == b"-1.25"));
    assert_eq!(bytes.len(), tile_bytes("charges", "velocities", 4).len());
    let frames: Vec<ConFrame> = ConFrameIterator::from_bytes(&bytes)
        .map(|item| item.expect("second charge frame"))
        .collect();
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[0].atom_data[0].charge(), Some(-0.25));
    assert_eq!(frames[1].atom_data[0].charge(), Some(-1.25));
    assert_eq!(frames[2].atom_data[0].charge(), Some(-0.25));
    assert_eq!(frames[3].atom_data[0].charge(), Some(-0.25));
    for threads in [1usize, 2, 4] {
        let layout = layout_bytes(&bytes).expect("layout");
        let n_frames = layout.n_frames;
        let n_atoms = layout.n_atoms;
        assert_eq!(n_frames, 4);
        let n1 = n_frames * n_atoms;
        let n3 = n1 * 3;
        let mut positions = vec![0.0; n3];
        let mut velocities = vec![0.0; n3];
        let mut charges = vec![0.0; n1];
        let filled = {
            let slabs = Slabs {
                positions: &mut positions,
                velocities: Some(&mut velocities),
                forces: None,
                energies: None,
                charges: Some(&mut charges),
                spins: None,
                magmoms: None,
                displacements: None,
                spreads: None,
            };
            if threads >= 2 {
                fill_bytes_threaded(
                    &bytes,
                    n_frames,
                    n_atoms,
                    layout.sections,
                    threads,
                    &layout.frame_offsets,
                    layout.frames_end,
                    slabs,
                )
            } else {
                fill_bytes(&bytes, n_frames, n_atoms, layout.sections, slabs)
            }
        };
        filled.unwrap_or_else(|err| panic!("second charge threads {threads}: {err:?}"));
        assert_eq!(charges[0], -0.25, "frame 0 threads {threads}");
        assert_eq!(charges[2 * n_atoms], -0.25, "frame 2 threads {threads}");
        assert_eq!(charges[3 * n_atoms], -0.25, "frame 3 threads {threads}");
        let reader = frames[1].atom_data[0].charge().expect("reader charge");
        assert_eq!(
            charges[n_atoms], reader,
            "frame 1 threads {threads} painted frame 0"
        );
    }
}

fn one_atom_section_frame(section: &str) -> String {
    let meta = if section.is_empty() {
        "{\"con_spec_version\":2}".to_string()
    } else {
        format!("{{\"con_spec_version\":2,\"sections\":[\"{section}\"]}}")
    };
    let mut text = format!(
        "\
seed
{meta}
1.0 1.0 1.0
90 90 90
0 0
0 0 0
1
1
1.0
H
Coordinates of Component 1
0.1 -0.2 0.3 0 0
"
    );
    match section {
        "energies" => text.push_str("\nH\nEnergies of Component 1\n-3.25 0 0\n"),
        "spreads" => text.push_str("\nH\nSpreads of Component 1\n0.4 0.5 0.6 0 0\n"),
        "" => {}
        other => panic!("section {other}"),
    }
    text
}

/// One of two frames omits energies or spreads. The union still has the
/// slab, and the omitted row stays at the caller's zero. Writing that
/// row anyway fails the fill, and the binding then says the sections differ.
fn assert_omitted_energy_and_spread_rows_stay_zero() {
    let cases = [
        ("energies", ""),
        ("", "energies"),
        ("spreads", ""),
        ("", "spreads"),
    ];
    for (left, right) in cases {
        let text = format!(
            "{}{}",
            one_atom_section_frame(left),
            one_atom_section_frame(right)
        );
        let bytes = text.into_bytes();
        let frames: Vec<ConFrame> = ConFrameIterator::from_bytes(&bytes)
            .map(|item| item.expect("omit frame"))
            .collect();
        assert_eq!(frames.len(), 2, "{left}/{right}");
        let layout = layout_bytes(&bytes).expect("omit layout");
        assert_eq!(layout.n_frames, 2);
        assert_eq!(layout.n_atoms, 1);
        // `layout_bytes` records the first frame only. The binding passes
        // the union from `union_section_flags`.
        let sections = union_section_flags(&bytes).expect("union");
        let name = format!("{left}|{right}");
        for threads in [1usize, 2, 4] {
            let n_frames = layout.n_frames;
            let n_atoms = layout.n_atoms;
            let n3 = n_frames * n_atoms * 3;
            let n1 = n_frames * n_atoms;
            let mut positions = vec![0.0; n3];
            let mut energies = sections.energies.then(|| vec![0.0; n1]);
            let mut spreads = sections.spreads.then(|| vec![0.0; n3]);
            let filled = {
                let slabs = Slabs {
                    positions: &mut positions,
                    velocities: None,
                    forces: None,
                    energies: energies.as_deref_mut(),
                    charges: None,
                    spins: None,
                    magmoms: None,
                    displacements: None,
                    spreads: spreads.as_deref_mut(),
                };
                fill_union_in_place(
                    &bytes,
                    n_frames,
                    n_atoms,
                    sections,
                    threads,
                    &layout.frame_offsets,
                    layout.frames_end,
                    slabs,
                )
            };
            filled.unwrap_or_else(|err| panic!("{name} threads {threads}: {err:?}"));
            if sections.energies {
                let got = energies.as_ref().expect("energies");
                for (frame_index, frame) in frames.iter().enumerate() {
                    match frame.atom_data[0].energy() {
                        Some(value) => assert_eq!(got[frame_index], value, "{name} {threads}"),
                        None => {
                            assert_eq!(got[frame_index], 0.0, "omitted energy {name} {threads}")
                        }
                    }
                }
            }
            if sections.spreads {
                let got = spreads.as_ref().expect("spreads");
                for (frame_index, frame) in frames.iter().enumerate() {
                    let row = [
                        got[frame_index * 3],
                        got[frame_index * 3 + 1],
                        got[frame_index * 3 + 2],
                    ];
                    match frame.atom_data[0].spread() {
                        Some(value) => assert_eq!(row, value, "{name} {threads}"),
                        None => assert_eq!(row, [0.0, 0.0, 0.0], "omitted spread {name} {threads}"),
                    }
                }
            }
        }
    }
}

/// A read window can end inside an undeclared velocity block. The bytes so
/// far look like a frame without velocities.
#[test]
fn a_velocity_block_longer_than_the_window_keeps_its_frame() {
    for atoms in [60, 140, 200, 260, 400, 900] {
        let rows = |row: &str| {
            (0..atoms)
                .map(|i| format!("{row} 0 {i}\n"))
                .collect::<String>()
        };
        let frame = format!(
            "title\n{{\"con_spec_version\":2,\"energy\":1.5}}\n10 10 10\n90 90 90\n\n\n1\n{atoms}\n1.0\nH\n\
             Coordinates of Component 1\n{}\nH\nVelocities of Component 1\n{}",
            rows("0.100000 0.200000 0.300000"),
            rows("0.010000 0.020000 0.030000"),
        );
        let layout = layout_bytes(frame.repeat(3).as_bytes()).expect("layout");
        assert!(layout.sections.velocities, "{atoms}");
        assert_eq!(
            layout.frame_offsets,
            [0, frame.len(), 2 * frame.len()],
            "{atoms}"
        );
    }
}
