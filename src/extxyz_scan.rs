// Copyright (c) readcon-core developers
//! Sequential extended-XYZ scan.
//!
//! One byte buffer, fixed token walks, and plain arrays. The comment
//! line supplies the lattice and the column layout.

use std::fmt::Write;
use std::fs;
use std::path::Path;

use crate::error::ConvertError;

#[derive(Debug, Clone)]
pub struct XyzColumn {
    pub name: String,
    pub kind: u8,
    pub width: usize,
    /// Text values for an `S` column. Empty for a numeric column.
    pub text: Vec<String>,
    /// Numeric values for an `R`, `I`, or `L` column, in column-major
    /// order within each atom. Empty for a text column.
    pub real: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct XyzTables {
    pub n_frames: usize,
    pub n_atoms: usize,
    pub positions: Vec<f64>,
    pub masses: Vec<f64>,
    pub cell: Vec<f64>,
    /// One symbol per atom, frame by frame. Empty when `uniform_species`
    /// is set, and empty when the file has no `species` column.
    pub species: Vec<String>,
    /// Every atom in every frame is this symbol. `species` is then empty
    /// so a million-atom copper frame does not allocate a string per atom.
    pub uniform_species: Option<String>,
    /// Distinct species strings. Empty when `species` or `uniform_species`
    /// already names every atom.
    pub species_pool: Vec<String>,
    /// One index into `species_pool` per atom, frame by frame.
    pub species_ids: Vec<u32>,
    /// Every per-atom column named by `Properties`, including species,
    /// positions, masses and forces.
    pub columns: Vec<XyzColumn>,
}

fn trim(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|index| index + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

/// A number may end only at the end of the slice or at whitespace.
///
/// `fast_float2::parse_partial` stops at the first byte that cannot
/// continue a number, so `1e2.3` parses as `1e2` with `.3` left over.
#[inline(always)]
fn ends_at_boundary(bytes: &[u8], consumed: usize) -> bool {
    consumed == bytes.len() || bytes[consumed].is_ascii_whitespace()
}

fn parse_f64(bytes: &[u8]) -> Result<f64, String> {
    let (value, consumed) =
        fast_float2::parse_partial::<f64, _>(bytes).map_err(|_| "float".to_string())?;
    // fast_float2 only returns Ok after consuming at least one digit.
    if !ends_at_boundary(bytes, consumed) {
        return Err("float".to_string());
    }
    Ok(value)
}

/// A file count that is safe to add to and multiply by a small constant.
///
/// `f64 as usize` saturates at `usize::MAX`. Adding 2 to that count
/// overflows, which is what a huge atom-count line used to do.
fn usize_count(value: f64) -> Option<usize> {
    if !value.is_finite() || value < 0.0 || value > (usize::MAX / 4) as f64 {
        return None;
    }
    Some(value as usize)
}

/// Index of the quote that closes the span opened just before `from`.
///
/// A backslash keeps the next byte out of the way, so `\"` stays inside the
/// span. `None` when the line ends first.
fn closing_quote(line: &[u8], from: usize) -> Option<usize> {
    let mut index = from;
    while index < line.len() {
        match line[index] {
            b'\\' => index += 2,
            b'"' => return Some(index),
            _ => index += 1,
        }
    }
    None
}

/// The value that follows `key` at `mark`: the bytes inside a quoted
/// span, or the rest of a bare token.
fn value_after(line: &[u8], mark: usize) -> &[u8] {
    if line.get(mark) == Some(&b'"') {
        let start = mark + 1;
        let end = closing_quote(line, start).unwrap_or(line.len());
        return &line[start..end];
    }
    let end = line[mark..]
        .iter()
        .position(|byte| byte.is_ascii_whitespace())
        .map_or(line.len(), |offset| mark + offset);
    &line[mark..end]
}

/// The value of `key` on a comment line.
///
/// A key counts only at the start of a token, or right after a closing
/// quote, and outside a quoted span, so a quoted value such as
/// `comment="Properties=..."` cannot hide the real key. A backslash escapes
/// a quote inside a span. A quote that never closes is searched as plain
/// text after its opening, wherever the key sits, as it always was.
fn quoted_after<'a>(line: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let mut index = 0;
    let mut token_start = true;
    while index < line.len() {
        if token_start && line[index..].starts_with(key) {
            return Some(value_after(line, index + key.len()));
        }
        if line[index] == b'"' {
            match closing_quote(line, index + 1) {
                Some(end) => {
                    index = end + 1;
                    token_start = true;
                    continue;
                }
                None => {
                    let rest = &line[index + 1..];
                    return rest
                        .windows(key.len())
                        .position(|window| window == key)
                        .map(|at| value_after(line, index + 1 + at + key.len()));
                }
            }
        }
        token_start = line[index].is_ascii_whitespace();
        index += 1;
    }
    None
}

struct ColumnSpec {
    name: String,
    kind: u8,
    width: usize,
    /// Token index of this column. The scanner walks fields in order, so
    /// production code does not read it; tests still check the layout.
    #[allow(dead_code)]
    offset: usize,
}

fn property_columns(properties: &[u8]) -> Result<Vec<ColumnSpec>, String> {
    let mut offset = 0;
    let mut columns = Vec::new();
    let mut rest = properties;
    let mut saw_pos = false;
    while !rest.is_empty() {
        let name_end = rest
            .iter()
            .position(|byte| *byte == b':')
            .ok_or("properties")?;
        let name = std::str::from_utf8(&rest[..name_end]).map_err(|_| "properties")?;
        rest = &rest[name_end + 1..];
        let kind_end = rest
            .iter()
            .position(|byte| *byte == b':')
            .ok_or("properties")?;
        if kind_end != 1 {
            return Err("properties".into());
        }
        let kind = rest[0];
        if !matches!(kind, b'S' | b'R' | b'I' | b'L') {
            return Err("properties".into());
        }
        rest = &rest[kind_end + 1..];
        let count_end = rest
            .iter()
            .position(|byte| *byte == b':')
            .unwrap_or(rest.len());
        let count = usize_count(parse_f64(&rest[..count_end])?).ok_or("properties")?;
        if count == 0 || count > 4096 {
            return Err("properties".into());
        }
        if name == "pos" {
            saw_pos = true;
            if count != 3 {
                return Err("pos".into());
            }
        }
        columns.push(ColumnSpec {
            name: name.to_string(),
            kind,
            width: count,
            offset,
        });
        offset += count;
        if count_end == rest.len() {
            break;
        }
        rest = &rest[count_end + 1..];
    }
    if !saw_pos {
        return Err("pos".into());
    }
    Ok(columns)
}

/// A logical of the extended XYZ format, `None` for any other token.
pub(crate) fn logical(token: &[u8]) -> Option<bool> {
    match token {
        b"T" | b"t" | b"1" | b"true" | b"True" | b"TRUE" => Some(true),
        b"F" | b"f" | b"0" | b"false" | b"False" | b"FALSE" => Some(false),
        _ => None,
    }
}

fn logical_value(token: &[u8]) -> f64 {
    f64::from(logical(token) == Some(true))
}

/// The six cell parameters of the nine `Lattice` numbers of frame `frame`.
///
/// A NaN or infinite lattice number is refused, naming `Lattice[i]` and the
/// frame, as is a parameter that comes out NaN or infinite (a zero vector has
/// no angle). The check is one test of fifteen numbers per frame.
fn lattice_cell(lattice: &[u8], frame: usize) -> Result<[f64; 6], ConvertError> {
    let mut values = [0.0; 9];
    let mut rest = trim(lattice);
    for slot in values.iter_mut() {
        rest = trim(rest);
        let (value, consumed) =
            fast_float2::parse_partial::<f64, _>(rest).map_err(|_| "lattice".to_string())?;
        if !ends_at_boundary(rest, consumed) {
            return Err("lattice".to_string().into());
        }
        *slot = value;
        rest = rest.get(consumed..).unwrap_or(b"");
    }
    if let Some(index) = values.iter().position(|value| !value.is_finite()) {
        return Err(non_finite_lattice_in(
            &format!("Lattice[{index}]"),
            values[index],
            frame,
        ));
    }
    let length = |i: usize| {
        (values[i] * values[i] + values[i + 1] * values[i + 1] + values[i + 2] * values[i + 2])
            .sqrt()
    };
    let la = length(0);
    let lb = length(3);
    let lc = length(6);
    let dot = |i: usize, j: usize| {
        values[i] * values[j] + values[i + 1] * values[j + 1] + values[i + 2] * values[j + 2]
    };
    let angle = |cos_v: f64| cos_v.clamp(-1.0, 1.0).acos().to_degrees();
    let gamma = angle(dot(0, 3) / (la * lb));
    let beta = angle(dot(0, 6) / (la * lc));
    let alpha = angle(dot(3, 6) / (lb * lc));
    let cell = [la, lb, lc, alpha, beta, gamma];
    if let Some(index) = cell.iter().position(|value| !value.is_finite()) {
        return Err(non_finite_lattice_in(
            &format!("cell[{index}]"),
            cell[index],
            frame,
        ));
    }
    Ok(cell)
}

/// [`ParseError::non_finite_cell`](crate::error::ParseError::non_finite_cell)
/// for a lattice or cell number.
#[cold]
fn non_finite_lattice(field: &str, value: f64) -> ConvertError {
    crate::error::ParseError::non_finite_cell(field, value).into()
}

/// [`non_finite_lattice`] that names frame `frame`.
#[cold]
fn non_finite_lattice_in(field: &str, value: f64, frame: usize) -> ConvertError {
    non_finite_lattice(field, value).in_frame(frame as u64)
}

fn next_field<'a>(line: &'a [u8], index: &mut usize) -> Option<&'a [u8]> {
    while *index < line.len() && line[*index].is_ascii_whitespace() {
        *index += 1;
    }
    if *index >= line.len() {
        return None;
    }
    let start = *index;
    while *index < line.len() && !line[*index].is_ascii_whitespace() {
        *index += 1;
    }
    Some(&line[start..*index])
}

fn intern_symbol(pool: &mut Vec<String>, token: &[u8]) -> u32 {
    // Compare the spelling that will be stored. A raw invalid token never
    // matches the U+FFFD string from the previous atom, so each repeat
    // became a new id on the serial scan and one id after a threaded merge.
    let decoded = String::from_utf8_lossy(token);
    for (index, known) in pool.iter().enumerate() {
        if known.as_str() == decoded.as_ref() {
            return index as u32;
        }
    }
    pool.push(decoded.into_owned());
    (pool.len() - 1) as u32
}

fn parse_token_f64(token: &[u8]) -> Result<f64, String> {
    let (value, consumed) =
        fast_float2::parse_partial::<f64, _>(token).map_err(|_| "float".to_string())?;
    if !ends_at_boundary(token, consumed) {
        return Err("float".to_string());
    }
    Ok(value)
}

/// One atom row, walked in place. Species symbols are interned. Numeric
/// fields use the same `fast_float2` call as the token parser, so the bits
/// match, and no token vector is built.
fn push_atom(
    line: &[u8],
    specs: &[ColumnSpec],
    columns: &mut [XyzColumn],
    pool: &mut Vec<String>,
    ids: &mut Vec<u32>,
) -> Result<(), String> {
    let mut index = 0usize;
    for (spec, column) in specs.iter().zip(columns.iter_mut()) {
        for _ in 0..spec.width {
            let token = next_field(line, &mut index).ok_or_else(|| "atom".to_string())?;
            match spec.kind {
                b'S' if spec.name == "species" && spec.width == 1 => {
                    ids.push(intern_symbol(pool, token));
                }
                b'S' => column
                    .text
                    .push(String::from_utf8_lossy(token).into_owned()),
                b'L' => column.real.push(logical_value(token)),
                _ => column.real.push(parse_token_f64(token)?),
            }
        }
    }
    Ok(())
}

pub fn tables_from_extxyz_bytes(bytes: &[u8]) -> Result<XyzTables, ConvertError> {
    scan_extxyz_bytes(bytes, 1)
}

/// One worker's species rows, sent as that worker finishes so the binding
/// can build frame tuples while the other workers are still scanning.
/// `frames == 0` is one slice of a single frame: `n_atoms` is the slice
/// length and the slices concatenate in `worker` order.
pub struct SpeciesBatch {
    pub worker: u16,
    pub n_atoms: usize,
    pub frames: usize,
    pub uniform: Option<String>,
    pub pool: Vec<String>,
    pub ids: Vec<u32>,
}

/// [`tables_from_extxyz_bytes`] using `workers` for the atom rows.
///
/// `workers < 2` is the serial scan. Two or more workers split frames
/// after the line index. The tables match the serial scan.
///
/// # Errors
///
/// [`ConvertError::Parse`] with [`crate::error::ParseError::NonFiniteValue`]
/// for a NaN or infinite `Lattice` number or cell parameter, naming the field
/// and the frame. [`ConvertError::Message`] for any other malformed input.
pub fn scan_extxyz_bytes(bytes: &[u8], workers: usize) -> Result<XyzTables, ConvertError> {
    tables_from_extxyz_bytes_reporting(bytes, workers, None)
}

/// Scan the extended-XYZ file at `path` on `workers` workers.
///
/// This is the body of the Python `read_extxyz` reader. Gzip and zstd input
/// is decoded first, and a regular file of nonzero length is mapped.
///
/// The path is opened once, so a named pipe is read like a file.
pub fn scan_extxyz_path(path: &Path, workers: usize) -> Result<XyzTables, ConvertError> {
    use crate::compression::ByteSource;
    let (source, _) =
        crate::compression::read_raw(path, true).map_err(|_| ConvertError::from("read"))?;
    match source {
        ByteSource::Map(map) => scan_extxyz_bytes(&map, workers),
        ByteSource::Buf(bytes) => {
            let bytes = crate::compression::inflate_owned(bytes)
                .map_err(|err| ConvertError::from(err.to_string()))?;
            scan_extxyz_bytes(&bytes, workers)
        }
    }
}

/// [`scan_extxyz_bytes`] with the error as its text.
/// [`ParseError::from_cell_text`](crate::error::ParseError::from_cell_text)
/// recovers a non-finite cell error from that text.
pub fn tables_from_extxyz_bytes_with_threads(
    bytes: &[u8],
    workers: usize,
) -> Result<XyzTables, String> {
    scan_extxyz_bytes(bytes, workers).map_err(String::from)
}

pub fn tables_from_extxyz_bytes_reporting(
    bytes: &[u8],
    workers: usize,
    batches: Option<&std::sync::mpsc::SyncSender<SpeciesBatch>>,
) -> Result<XyzTables, ConvertError> {
    if workers < 2 {
        return tables_serial(bytes);
    }
    #[cfg(feature = "parallel")]
    if let Some(parsed) = tables_stream_parallel(bytes, workers, batches) {
        return parsed;
    }
    let lines = split_lines_fast(bytes, workers);
    let mut specs: Vec<ColumnSpec> = Vec::new();
    let mut first_props: &[u8] = b"";
    let mut starts = Vec::new();
    let mut mark = 0usize;
    let mut n_atoms = 0usize;
    if let Some(tiled) = uniform_extxyz_frames(&lines, workers) {
        specs = tiled.0;
        n_atoms = tiled.1;
        starts = tiled.2;
        mark = lines.len();
    }
    while mark < lines.len() {
        let count_line = trim(lines[mark]);
        if count_line.is_empty() {
            mark += 1;
            continue;
        }
        let count = usize_count(parse_f64(count_line)?).ok_or("atoms")?;
        if mark + 1 >= lines.len() {
            return Err("comment".into());
        }
        let comment = lines[mark + 1];
        let properties = quoted_after(comment, b"Properties=").ok_or("properties")?;
        if starts.is_empty() {
            specs = property_columns(properties)?;
            first_props = properties;
            n_atoms = count;
        } else if count != n_atoms || properties != first_props {
            // Same property bytes as frame 0. Re-parsing the column list
            // allocated a fresh name string per column per frame.
            return Err("properties".into());
        }
        mark += 2;
        if mark
            .checked_add(count)
            .map(|end| end > lines.len())
            .unwrap_or(true)
        {
            return Err("atoms".into());
        }
        starts.push(mark);
        mark += count;
    }
    let n_frames = starts.len();
    if n_frames == 0 {
        return Err("no frames".into());
    }
    // Each stored number occupies at least one byte of the file. A width
    // times the atom count must not reserve more than that.
    let atoms = n_frames.checked_mul(n_atoms).ok_or("atoms")?;
    let mut slots = 0usize;
    for spec in &specs {
        let lane = atoms.checked_mul(spec.width.max(1)).ok_or("atoms")?;
        slots = slots.checked_add(lane).ok_or("atoms")?;
    }
    if slots > bytes.len() {
        return Err("atoms".into());
    }
    let fast_nfloat = species_pos_width(&specs);
    let mut cell = vec![0.0f64; n_frames * 6];
    let cell_ptr = cell.as_mut_ptr() as usize;
    let mut columns: Vec<XyzColumn> = specs
        .iter()
        .map(|spec| {
            let n = n_frames * n_atoms * spec.width;
            XyzColumn {
                name: spec.name.clone(),
                kind: spec.kind,
                width: spec.width,
                text: if spec.kind == b'S' && fast_nfloat.is_none() {
                    Vec::with_capacity(n)
                } else {
                    Vec::new()
                },
                real: if spec.kind == b'S' {
                    Vec::new()
                } else {
                    // Workers write each lane, then `assemble_tables` sets
                    // the length. Publishing the length first would drop
                    // uninitialised floats if a worker returned early.
                    Vec::with_capacity(n)
                },
            }
        })
        .collect();
    if let Some(nfloat) = fast_nfloat {
        return fill_species_pos_parallel(
            XyzShape {
                frames: n_frames,
                atoms: n_atoms,
                nfloat,
            },
            workers,
            &lines,
            &starts,
            cell,
            columns,
            batches,
        );
    }
    let chunk = n_frames.div_ceil(workers).max(1);
    // One fat frame has no frame axis to split. Splitting the atoms keeps
    // eight workers from doing the whole body on one thread after the
    // line index, which was slower than the serial scan.
    let column_ptrs: Vec<(usize, usize, u8, usize)> = columns
        .iter_mut()
        .map(|column| {
            (
                column.text.as_mut_ptr() as usize,
                column.real.as_mut_ptr() as usize,
                column.kind,
                column.width,
            )
        })
        .collect();
    let spec_ref = &specs;
    let line_ref = &lines;
    let wide_atoms = n_frames == 1 && n_atoms >= 4096 && workers >= 2;
    type WorkerSpecies = (Vec<String>, Vec<u32>);
    let worker_species = std::thread::scope(|scope| -> Result<Vec<WorkerSpecies>, ConvertError> {
        let mut handles = Vec::new();
        for worker in 0..workers {
            let (frame_from, frame_to, atom_from, atom_to) = if wide_atoms {
                let atom_chunk = n_atoms.div_ceil(workers);
                let atom_from = worker * atom_chunk;
                if atom_from >= n_atoms {
                    break;
                }
                (0, 1, atom_from, (atom_from + atom_chunk).min(n_atoms))
            } else {
                let from = worker * chunk;
                if from >= n_frames {
                    break;
                }
                (from, (from + chunk).min(n_frames), 0, n_atoms)
            };
            let column_ptrs = &column_ptrs;
            let starts = &starts;
            handles.push(
                scope.spawn(move || -> Result<(Vec<String>, Vec<u32>), ConvertError> {
                    let mut pool = Vec::new();
                    let mut ids = Vec::new();
                    for frame in frame_from..frame_to {
                        let comment = line_ref[starts[frame] - 1];
                        let lattice = quoted_after(comment, b"Lattice=").ok_or("lattice")?;
                        let frame_cell = lattice_cell(lattice, frame)?;
                        if atom_from == 0 {
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    frame_cell.as_ptr(),
                                    (cell_ptr as *mut f64).add(frame * 6),
                                    6,
                                );
                            }
                        }
                        let base_atom = frame * n_atoms;
                        for (offset, line) in line_ref
                            [starts[frame] + atom_from..starts[frame] + atom_to]
                            .iter()
                            .enumerate()
                        {
                            let atom = atom_from + offset;
                            let mut cursor = 0usize;
                            for (col, spec) in spec_ref.iter().enumerate() {
                                let (text_ptr, real_ptr, kind, width) = column_ptrs[col];
                                for slot in 0..width {
                                    let token = next_field(line, &mut cursor).ok_or("atom")?;
                                    let index = (base_atom + atom) * width + slot;
                                    if kind == b'S' && spec.name == "species" && width == 1 {
                                        ids.push(intern_symbol(&mut pool, token));
                                    } else if kind == b'S' {
                                        let text = String::from_utf8_lossy(token).into_owned();
                                        unsafe {
                                            std::ptr::write(
                                                (text_ptr as *mut String).add(index),
                                                text,
                                            );
                                        }
                                    } else {
                                        let value = if kind == b'L' {
                                            logical_value(token)
                                        } else {
                                            parse_token_f64(token)?
                                        };
                                        unsafe {
                                            *((real_ptr as *mut f64).add(index)) = value;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Ok((pool, ids))
                }),
            );
        }
        let mut chunks = Vec::new();
        for handle in handles {
            match handle.join() {
                Ok(Ok(chunk)) => chunks.push(chunk),
                Ok(Err(err)) => {
                    for column in &mut columns {
                        std::mem::forget(std::mem::take(&mut column.text));
                    }
                    return Err(err);
                }
                Err(_) => {
                    for column in &mut columns {
                        std::mem::forget(std::mem::take(&mut column.text));
                    }
                    return Err("atom".into());
                }
            }
        }
        Ok(chunks)
    })?;
    for column in &mut columns {
        if column.kind == b'S' && column.name != "species" {
            let n = n_frames * n_atoms * column.width;
            unsafe { column.text.set_len(n) };
        }
    }
    let mut tables = assemble_tables(n_frames, n_atoms, cell, columns)?;
    let (pool, ids) = merge_species_chunks(worker_species);
    if !ids.is_empty() {
        tables.species_pool = pool;
        tables.species_ids = ids;
    }
    Ok(tables)
}

/// A file of identical frames: `count` lines, one comment, `count` atom
/// lines, repeated with no blank lines. The frame starts are arithmetic.
/// A parallel check rejects a file that only looks tiled.
fn uniform_extxyz_frames(
    lines: &[&[u8]],
    workers: usize,
) -> Option<(Vec<ColumnSpec>, usize, Vec<usize>)> {
    if lines.len() < 2 {
        return None;
    }
    let count = usize_count(parse_f64(trim(lines[0])).ok()?)?;
    if count == 0 {
        return None;
    }
    let stride = 2usize.checked_add(count)?;
    if !lines.len().is_multiple_of(stride) {
        return None;
    }
    let n_frames = lines.len() / stride;
    let properties = quoted_after(lines[1], b"Properties=")?;
    let specs = property_columns(properties).ok()?;
    let ok = std::thread::scope(|scope| {
        let chunk = n_frames.div_ceil(workers.max(1)).max(1);
        let mut handles = Vec::new();
        for worker in 0..workers.max(1) {
            let from = worker * chunk;
            if from >= n_frames {
                break;
            }
            let to = (from + chunk).min(n_frames);
            handles.push(scope.spawn(move || {
                for frame in from..to {
                    if frame == 0 {
                        continue;
                    }
                    let base = frame * stride;
                    let Ok(parsed) = parse_f64(trim(lines[base])) else {
                        return false;
                    };
                    if parsed as usize != count {
                        return false;
                    }
                    match quoted_after(lines[base + 1], b"Properties=") {
                        Some(props) if props == properties => {}
                        _ => return false,
                    }
                }
                true
            }));
        }
        handles
            .into_iter()
            .all(|handle| handle.join().unwrap_or(false))
    });
    if !ok {
        return None;
    }
    let starts = (0..n_frames).map(|frame| frame * stride + 2).collect();
    Some((specs, count, starts))
}

fn split_lines_fast(bytes: &[u8], workers: usize) -> Vec<&[u8]> {
    #[cfg(feature = "parallel")]
    {
        if workers >= 2 && bytes.len() >= (1 << 20) {
            return split_lines_indexed(bytes, workers);
        }
    }
    let _ = workers;
    split_lines(bytes)
}

#[cfg(feature = "parallel")]
fn split_lines_indexed(bytes: &[u8], workers: usize) -> Vec<&[u8]> {
    let newlines = crate::parser::newline_index(bytes, workers);
    let n = if bytes.is_empty() {
        0
    } else if bytes.last() == Some(&b'\n') {
        newlines.len()
    } else {
        newlines.len() + 1
    };
    let mut lines: Vec<&[u8]> = Vec::with_capacity(n);
    if n == 0 {
        return lines;
    }
    // The length stays 0 until every slot has a line. `&[u8]` has no
    // destructor, so a short write still drops the empty vector.
    let ptr = lines.as_mut_ptr() as usize;
    let newlines = &newlines;
    let chunk = n.div_ceil(workers.max(1)).max(1);
    std::thread::scope(|scope| {
        for worker in 0..workers {
            let from = worker * chunk;
            if from >= n {
                break;
            }
            let to = (from + chunk).min(n);
            scope.spawn(move || {
                for i in from..to {
                    let start = if i == 0 { 0 } else { newlines[i - 1] + 1 };
                    let mut end = if i < newlines.len() {
                        newlines[i]
                    } else {
                        bytes.len()
                    };
                    if end > start && bytes[end - 1] == b'\r' {
                        end -= 1;
                    }
                    unsafe {
                        *((ptr as *mut &[u8]).add(i)) = &bytes[start..end];
                    }
                }
            });
        }
    });
    // SAFETY: the scope wrote lines[0..n] before returning.
    unsafe { lines.set_len(n) };
    lines
}

fn split_lines(bytes: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let start = index;
        while index < bytes.len() && bytes[index] != b'\n' {
            index += 1;
        }
        let mut line = &bytes[start..index];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        lines.push(line);
        if index < bytes.len() {
            index += 1;
        }
    }
    lines
}

fn species_pos_width(specs: &[ColumnSpec]) -> Option<usize> {
    match specs {
        [species, pos]
            if species.name == "species"
                && species.kind == b'S'
                && species.width == 1
                && pos.name == "pos"
                && pos.kind == b'R'
                && pos.width == 3 =>
        {
            Some(3)
        }
        [species, pos, mass]
            if species.name == "species"
                && species.kind == b'S'
                && species.width == 1
                && pos.name == "pos"
                && pos.kind == b'R'
                && pos.width == 3
                && (mass.name == "masses" || mass.name == "mass")
                && mass.kind == b'R'
                && mass.width == 1 =>
        {
            Some(4)
        }
        _ => None,
    }
}

enum SpeciesChunk {
    Uniform { symbol: String, atoms: usize },
    Mixed { pool: Vec<String>, ids: Vec<u32> },
}

fn merge_species_chunks(chunks: Vec<(Vec<String>, Vec<u32>)>) -> (Vec<String>, Vec<u32>) {
    let mut pool = Vec::new();
    let mut ids = Vec::new();
    for (local, local_ids) in chunks {
        if local.is_empty() {
            continue;
        }
        let mut map = vec![0u32; local.len()];
        for (index, symbol) in local.into_iter().enumerate() {
            map[index] = intern_symbol(&mut pool, symbol.as_bytes());
        }
        ids.extend(local_ids.into_iter().map(|id| map[id as usize]));
    }
    (pool, ids)
}

struct XyzShape {
    frames: usize,
    atoms: usize,
    nfloat: usize,
}

/// Species and positions (and an optional mass) with no per-atom string
/// until a frame actually mixes symbols.
fn fill_species_pos_parallel(
    shape: XyzShape,
    workers: usize,
    lines: &[&[u8]],
    starts: &[usize],
    mut cell: Vec<f64>,
    columns: Vec<XyzColumn>,
    batches: Option<&std::sync::mpsc::SyncSender<SpeciesBatch>>,
) -> Result<XyzTables, ConvertError> {
    let XyzShape {
        frames: n_frames,
        atoms: n_atoms,
        nfloat,
    } = shape;
    let cell_ptr = cell.as_mut_ptr() as usize;
    let pos_ptr = columns
        .iter()
        .find(|column| column.name == "pos")
        .map(|column| column.real.as_ptr() as usize)
        .ok_or("pos")?;
    let mass_ptr = columns
        .iter()
        .find(|column| column.name == "masses" || column.name == "mass")
        .map(|column| column.real.as_ptr() as usize);
    if n_frames == 1 && n_atoms >= 4096 && workers >= 2 {
        let comment = lines[starts[0] - 1];
        let lattice = quoted_after(comment, b"Lattice=").ok_or("lattice")?;
        let frame_cell = lattice_cell(lattice, 0)?;
        cell[..6].copy_from_slice(&frame_cell);
        let chunk = n_atoms.div_ceil(workers);
        let line0 = starts[0];
        let chunks = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for worker in 0..workers {
                let from = worker * chunk;
                if from >= n_atoms {
                    break;
                }
                let to = (from + chunk).min(n_atoms);
                handles.push(scope.spawn(move || -> Result<SpeciesChunk, ConvertError> {
                    let mut pool = Vec::new();
                    let mut ids = Vec::with_capacity(to - from);
                    for atom in from..to {
                        let line = lines[line0 + atom];
                        let Some((sym, xyz, mass)) = species_pos_fields(line, nfloat) else {
                            return Err("atom".into());
                        };
                        ids.push(intern_symbol(&mut pool, sym));
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                xyz.as_ptr(),
                                (pos_ptr as *mut f64).add(atom * 3),
                                3,
                            );
                        }
                        if let (Some(mass), Some(dest)) = (mass, mass_ptr) {
                            unsafe {
                                *((dest as *mut f64).add(atom)) = mass;
                            }
                        }
                    }
                    let chunk = if pool.len() == 1 {
                        SpeciesChunk::Uniform {
                            symbol: pool.pop().unwrap_or_default(),
                            atoms: ids.len(),
                        }
                    } else {
                        SpeciesChunk::Mixed { pool, ids }
                    };
                    emit_species(batches, worker as u16, 0, &chunk);
                    Ok(chunk)
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap_or_else(|_| Err("atom".into())))
                .collect::<Result<Vec<_>, ConvertError>>()
        })?;
        let mut tables = assemble_tables(n_frames, n_atoms, cell, columns)?;
        let shared = match chunks.first() {
            Some(SpeciesChunk::Uniform { symbol, .. }) => Some(symbol.clone()),
            _ => None,
        };
        let same = shared.as_ref().is_some_and(|symbol| {
            chunks.iter().all(
                |chunk| matches!(chunk, SpeciesChunk::Uniform { symbol: got, .. } if got == symbol),
            )
        });
        if same {
            tables.uniform_species = shared;
            return Ok(tables);
        }
        let mut pool = Vec::new();
        let mut ids = Vec::with_capacity(n_atoms);
        for chunk in chunks {
            match chunk {
                SpeciesChunk::Uniform { symbol, atoms } => {
                    let id = intern_symbol(&mut pool, symbol.as_bytes());
                    ids.extend(std::iter::repeat_n(id, atoms));
                }
                SpeciesChunk::Mixed {
                    pool: local,
                    ids: local_ids,
                } => {
                    let mut map = vec![0u32; local.len()];
                    for (index, symbol) in local.into_iter().enumerate() {
                        map[index] = intern_symbol(&mut pool, symbol.as_bytes());
                    }
                    ids.extend(local_ids.into_iter().map(|id| map[id as usize]));
                }
            }
        }
        tables.species_pool = pool;
        tables.species_ids = ids;
        return Ok(tables);
    }
    let chunk = n_frames.div_ceil(workers).max(1);
    let chunks = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for worker in 0..workers {
            let from = worker * chunk;
            if from >= n_frames {
                break;
            }
            let to = (from + chunk).min(n_frames);
            handles.push(scope.spawn(move || -> Result<SpeciesChunk, ConvertError> {
                let mut pool = Vec::new();
                let mut ids = Vec::with_capacity((to - from) * n_atoms);
                for frame in from..to {
                    let comment = lines[starts[frame] - 1];
                    let lattice = quoted_after(comment, b"Lattice=").ok_or("lattice")?;
                    let frame_cell = lattice_cell(lattice, frame)?;
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            frame_cell.as_ptr(),
                            (cell_ptr as *mut f64).add(frame * 6),
                            6,
                        );
                    }
                    let base = frame * n_atoms;
                    for atom in 0..n_atoms {
                        let line = lines[starts[frame] + atom];
                        let Some((sym, xyz, mass)) = species_pos_fields(line, nfloat) else {
                            return Err("atom".into());
                        };
                        ids.push(intern_symbol(&mut pool, sym));
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                xyz.as_ptr(),
                                (pos_ptr as *mut f64).add((base + atom) * 3),
                                3,
                            );
                        }
                        if let (Some(mass), Some(dest)) = (mass, mass_ptr) {
                            unsafe {
                                *((dest as *mut f64).add(base + atom)) = mass;
                            }
                        }
                    }
                }
                let frames = ids.len().checked_div(n_atoms).unwrap_or(0);
                let chunk = if pool.len() == 1 {
                    SpeciesChunk::Uniform {
                        symbol: pool.pop().unwrap_or_default(),
                        atoms: ids.len(),
                    }
                } else {
                    SpeciesChunk::Mixed { pool, ids }
                };
                emit_species(batches, worker as u16, frames, &chunk);
                Ok(chunk)
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or_else(|_| Err("atom".into())))
            .collect::<Result<Vec<_>, ConvertError>>()
    })?;
    let mut tables = assemble_tables(n_frames, n_atoms, cell, columns)?;
    let shared = match chunks.first() {
        Some(SpeciesChunk::Uniform { symbol, .. }) => Some(symbol.clone()),
        _ => None,
    };
    let same = shared.as_ref().is_some_and(|symbol| {
        chunks.iter().all(
            |chunk| matches!(chunk, SpeciesChunk::Uniform { symbol: got, .. } if got == symbol),
        )
    });
    if same {
        tables.uniform_species = shared;
        return Ok(tables);
    }
    let mut pool = Vec::new();
    let mut ids = Vec::with_capacity(n_frames * n_atoms);
    for chunk in chunks {
        match chunk {
            SpeciesChunk::Uniform { symbol, atoms } => {
                let id = intern_symbol(&mut pool, symbol.as_bytes());
                ids.extend(std::iter::repeat_n(id, atoms));
            }
            SpeciesChunk::Mixed {
                pool: local,
                ids: local_ids,
            } => {
                let mut map = vec![0u32; local.len()];
                for (index, symbol) in local.into_iter().enumerate() {
                    map[index] = intern_symbol(&mut pool, symbol.as_bytes());
                }
                ids.extend(local_ids.into_iter().map(|id| map[id as usize]));
            }
        }
    }
    tables.species_pool = pool;
    tables.species_ids = ids;
    Ok(tables)
}

fn fill_nan(n: usize) -> Vec<f64> {
    let mut values = Vec::with_capacity(n);
    if n == 0 {
        return values;
    }
    let ptr = values.as_mut_ptr() as usize;
    let threads = (n / 65_536).clamp(1, 8);
    std::thread::scope(|scope| {
        let chunk = n.div_ceil(threads);
        for thread in 0..threads {
            let from = thread * chunk;
            if from >= n {
                break;
            }
            let to = (from + chunk).min(n);
            scope.spawn(move || unsafe {
                let dest = ptr as *mut f64;
                for index in from..to {
                    *dest.add(index) = f64::NAN;
                }
            });
        }
    });
    // SAFETY: every index in 0..n was assigned above.
    unsafe { values.set_len(n) };
    values
}

fn emit_species(
    batches: Option<&std::sync::mpsc::SyncSender<SpeciesBatch>>,
    worker: u16,
    frames: usize,
    chunk: &SpeciesChunk,
) {
    let Some(tx) = batches else {
        return;
    };
    let batch = match chunk {
        SpeciesChunk::Uniform { symbol, atoms } => SpeciesBatch {
            worker,
            n_atoms: if frames == 0 {
                *atoms
            } else {
                atoms / frames.max(1)
            },
            frames,
            uniform: Some(symbol.clone()),
            pool: Vec::new(),
            ids: Vec::new(),
        },
        SpeciesChunk::Mixed { pool, ids } => SpeciesBatch {
            worker,
            n_atoms: if frames == 0 {
                ids.len()
            } else {
                ids.len() / frames.max(1)
            },
            frames,
            uniform: None,
            pool: pool.clone(),
            ids: ids.clone(),
        },
    };
    let _ = tx.send(batch);
}

fn assemble_tables(
    n_frames: usize,
    n_atoms: usize,
    cell: Vec<f64>,
    mut columns: Vec<XyzColumn>,
) -> Result<XyzTables, ConvertError> {
    for column in &mut columns {
        if column.kind == b'S' {
            continue;
        }
        let n = n_frames
            .saturating_mul(n_atoms)
            .saturating_mul(column.width);
        if column.real.len() == n {
            continue;
        }
        if column.real.capacity() < n {
            return Err("pos".into());
        }
        // SAFETY: the workers finished writing this column. The length
        // stayed 0 so an error path drops an empty allocation.
        unsafe { column.real.set_len(n) };
    }
    let mut positions = Vec::new();
    let mut masses = fill_nan(n_frames * n_atoms);
    let mut species = Vec::new();
    // One `pos` column is the slab, so the column itself can be emptied.
    // A second `pos` column has to stay in the table: moving each one
    // into `positions` drops the earlier column on the floor.
    let pos_columns = columns.iter().filter(|column| column.name == "pos").count();
    for column in &mut columns {
        if column.name == "pos" {
            if pos_columns > 1 {
                positions.clone_from(&column.real);
            } else {
                positions = std::mem::take(&mut column.real);
            }
        } else if column.name == "masses" || column.name == "mass" {
            if column.width == 1 {
                masses = std::mem::take(&mut column.real);
            }
        } else if column.name == "species" && column.width == 1 {
            // The parallel scan wrote each symbol once, into this column.
            // Moving it is the species table. A second clone of every
            // string was the serial tail.
            species = std::mem::take(&mut column.text);
        }
    }
    if positions.len() != n_frames * n_atoms * 3 {
        return Err("pos".into());
    }
    Ok(XyzTables {
        n_frames,
        n_atoms,
        positions,
        masses,
        cell,
        species,
        uniform_species: None,
        species_pool: Vec::new(),
        species_ids: Vec::new(),
        columns,
    })
}

/// One wide frame of [`tables_stream`], split by atom instead of by a
/// line-pointer vector. `None` means the file is not that shape and the
/// caller keeps the frame walker. Output matches the serial stream,
/// including intern order and `uniform_species` staying empty.
#[cfg(feature = "parallel")]
fn tables_stream_parallel(
    bytes: &[u8],
    workers: usize,
    batches: Option<&std::sync::mpsc::SyncSender<SpeciesBatch>>,
) -> Option<Result<XyzTables, ConvertError>> {
    if workers < 2 || bytes.len() < (1 << 20) {
        return None;
    }
    let (count_end, count_line) = line_span(bytes, 0)?;
    let count_line = trim(count_line);
    if count_line.is_empty() {
        return None;
    }
    let n_atoms = usize_count(parse_f64(count_line).ok()?)?;
    if n_atoms == 0 {
        return None;
    }
    let (body, comment) = line_span(bytes, count_end)?;
    let properties = quoted_after(comment, b"Properties=")?;
    let specs = property_columns(properties).ok()?;
    if !stream_layout(&specs) || !parallel_stream_columns(&specs) {
        return None;
    }
    // One fat frame is split by atoms. A long series of small frames is
    // split by frame, still on this scanner, so the line-pointer vector
    // is not built.
    if n_atoms >= 4096 && bytes.len() <= n_atoms.saturating_mul(512) {
        let lattice = quoted_after(comment, b"Lattice=")?;
        let frame_cell = lattice_cell(lattice, 0).ok()?;
        if let Ok((chunks, end)) = crate::parser::plan_coord_chunks(bytes, body, n_atoms, workers) {
            let mut cursor = end;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor == bytes.len() {
                return fill_stream_chunks(bytes, n_atoms, &specs, frame_cell, &chunks, batches)
                    .map(Ok);
            }
        }
    }
    fill_stream_frames(bytes, n_atoms, properties, &specs, workers, batches).map(Ok)
}

#[cfg(feature = "parallel")]
fn indexed_line<'a>(bytes: &'a [u8], newlines: &[usize], index: usize) -> &'a [u8] {
    let start = if index == 0 {
        0
    } else {
        newlines[index - 1] + 1
    };
    let mut end = if index < newlines.len() {
        newlines[index]
    } else {
        bytes.len()
    };
    if end > start && bytes[end - 1] == b'\r' {
        end -= 1;
    }
    if start >= bytes.len() || start > end {
        return &[];
    }
    &bytes[start..end.min(bytes.len())]
}

/// Many frames of one streaming layout. Frame starts are arithmetic in
/// the newline index, and each worker parses a run of frames.
#[cfg(feature = "parallel")]
fn fill_stream_frames(
    bytes: &[u8],
    n_atoms: usize,
    properties: &[u8],
    specs: &[ColumnSpec],
    workers: usize,
    batches: Option<&std::sync::mpsc::SyncSender<SpeciesBatch>>,
) -> Option<XyzTables> {
    let newlines = crate::parser::newline_index(bytes, workers);
    let n_lines = if bytes.last() == Some(&b'\n') {
        newlines.len()
    } else if bytes.is_empty() {
        0
    } else {
        newlines.len() + 1
    };
    let stride = n_atoms.saturating_add(2);
    if stride < 2 || n_lines < stride || !n_lines.is_multiple_of(stride) {
        return None;
    }
    let n_frames = n_lines / stride;
    if n_frames < 2 {
        return None;
    }
    let total = n_frames.saturating_mul(n_atoms);
    let mut positions = Vec::<f64>::with_capacity(total.saturating_mul(3));
    let mut mass_slot = None;
    let mut extra_at = vec![None; specs.len()];
    let mut extras: Vec<Vec<f64>> = Vec::new();
    for (index, spec) in specs.iter().enumerate() {
        if spec.name == "masses" || spec.name == "mass" {
            mass_slot = Some(index);
        } else if index > 0 && spec.name != "pos" && spec.kind != b'S' {
            extra_at[index] = Some(extras.len());
            extras.push(Vec::with_capacity(total.saturating_mul(spec.width)));
        }
    }
    let mut masses = if mass_slot.is_some() {
        Vec::with_capacity(total)
    } else {
        Vec::new()
    };
    let mut cell = Vec::<f64>::with_capacity(n_frames.saturating_mul(6));
    let pos_ptr = positions.as_mut_ptr() as usize;
    let mass_ptr = masses.as_mut_ptr() as usize;
    let cell_ptr = cell.as_mut_ptr() as usize;
    let extra_ptrs: Vec<usize> = (0..specs.len())
        .map(|index| {
            extra_at[index]
                .map(|extra| extras[extra].as_mut_ptr() as usize)
                .unwrap_or(0)
        })
        .collect();
    let frame_chunk = n_frames.div_ceil(workers.max(1)).max(1);
    let mut slots: Vec<Option<(Vec<String>, Vec<u32>)>> = Vec::new();
    let worker_count = n_frames.div_ceil(frame_chunk).min(workers.max(1));
    slots.resize_with(worker_count, || None);
    let slots_ptr = slots.as_mut_ptr() as usize;
    let extra_ptrs = extra_ptrs.as_slice();
    crate::parser::on_pool(worker_count.max(1), || {
        use rayon::prelude::*;
        (0..worker_count).into_par_iter().for_each(|worker| {
            let frame_from = worker * frame_chunk;
            let frame_to = (frame_from + frame_chunk).min(n_frames);
            let mut pool = Vec::new();
            let mut keys = Vec::new();
            let slots = stream_slots(specs, pos_ptr, mass_ptr, extra_ptrs);
            let mut ids = Vec::with_capacity((frame_to - frame_from).saturating_mul(n_atoms));
            for frame in frame_from..frame_to {
                let count_line = indexed_line(bytes, &newlines, frame * stride);
                let Ok(parsed) = parse_f64(trim(count_line)) else {
                    return;
                };
                if parsed as usize != n_atoms {
                    return;
                }
                let comment = indexed_line(bytes, &newlines, frame * stride + 1);
                let Some(props) = quoted_after(comment, b"Properties=") else {
                    return;
                };
                if props != properties {
                    return;
                }
                let Some(lattice) = quoted_after(comment, b"Lattice=") else {
                    return;
                };
                let Ok(frame_cell) = lattice_cell(lattice, frame) else {
                    return;
                };
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        frame_cell.as_ptr(),
                        (cell_ptr as *mut f64).add(frame * 6),
                        6,
                    );
                }
                let mut pos = if frame * stride + 2 == 0 {
                    0
                } else {
                    newlines[frame * stride + 1] + 1
                };
                for atom in 0..n_atoms {
                    let (next, line) = match line_span(bytes, pos) {
                        Some(pair) => pair,
                        None => return,
                    };
                    pos = next;
                    if !write_stream_line(
                        line,
                        &slots,
                        &mut pool,
                        &mut keys,
                        &mut ids,
                        frame * n_atoms + atom,
                    ) {
                        return;
                    }
                }
            }
            unsafe {
                *(slots_ptr as *mut Option<(Vec<String>, Vec<u32>)>).add(worker) =
                    Some((pool, ids));
            }
        });
    });
    let mut worker_species = Vec::with_capacity(slots.len());
    for slot in slots {
        worker_species.push(slot?);
    }
    if batches.is_some() {
        for (worker, (local_pool, local_ids)) in worker_species.iter().enumerate() {
            let chunk = if local_pool.len() == 1 {
                SpeciesChunk::Uniform {
                    symbol: local_pool[0].clone(),
                    atoms: local_ids.len(),
                }
            } else {
                SpeciesChunk::Mixed {
                    pool: local_pool.clone(),
                    ids: local_ids.clone(),
                }
            };
            let frames = if n_atoms == 0 {
                0
            } else {
                local_ids.len() / n_atoms
            };
            emit_species(batches, worker as u16, frames, &chunk);
        }
    }
    unsafe {
        positions.set_len(total * 3);
        if mass_slot.is_some() {
            masses.set_len(total);
        }
        cell.set_len(n_frames * 6);
        for (index, spec) in specs.iter().enumerate() {
            if let Some(extra) = extra_at[index] {
                extras[extra].set_len(total * spec.width);
            }
        }
    }
    let (pool, ids) = combine_species(worker_species, total);
    if pool.is_empty() {
        return None;
    }
    if mass_slot.is_none() {
        masses = vec![f64::NAN; total];
    }
    let mut columns = Vec::with_capacity(specs.len());
    for (index, spec) in specs.iter().enumerate() {
        let real = if spec.kind == b'S' || spec.name == "pos" || Some(index) == mass_slot {
            Vec::new()
        } else if let Some(extra) = extra_at[index] {
            std::mem::take(&mut extras[extra])
        } else {
            Vec::new()
        };
        columns.push(XyzColumn {
            name: spec.name.clone(),
            kind: spec.kind,
            width: spec.width,
            text: Vec::new(),
            real,
        });
    }
    Some(XyzTables {
        n_frames,
        n_atoms,
        positions,
        masses,
        cell,
        species: Vec::new(),
        uniform_species: None,
        species_pool: pool,
        species_ids: ids,
        columns,
    })
}

#[cfg(feature = "parallel")]
fn combine_species(
    worker_species: Vec<(Vec<String>, Vec<u32>)>,
    n_atoms: usize,
) -> (Vec<String>, Vec<u32>) {
    let mut pool = Vec::new();
    let mut maps = Vec::with_capacity(worker_species.len());
    let mut locals = Vec::with_capacity(worker_species.len());
    for (local_pool, local_ids) in worker_species {
        let mut map = Vec::with_capacity(local_pool.len());
        for symbol in &local_pool {
            map.push(intern_symbol(&mut pool, symbol.as_bytes()));
        }
        maps.push(map);
        locals.push(local_ids);
    }
    let mut base = 0usize;
    for local in &locals {
        base += local.len();
    }
    if base != n_atoms {
        return (Vec::new(), Vec::new());
    }
    let ids = if pool.len() <= 1 {
        vec![0u32; n_atoms]
    } else {
        let mut ids = Vec::<u32>::with_capacity(n_atoms);
        let ptr = ids.as_mut_ptr() as usize;
        let mut spans = Vec::with_capacity(locals.len());
        let mut at = 0usize;
        for local in &locals {
            spans.push(at);
            at += local.len();
        }
        crate::parser::on_pool(locals.len().max(1), || {
            use rayon::prelude::*;
            (0..locals.len()).into_par_iter().for_each(|worker| {
                let map = &maps[worker];
                let local = &locals[worker];
                let start = spans[worker];
                for (offset, id) in local.iter().enumerate() {
                    unsafe {
                        *((ptr as *mut u32).add(start + offset)) = map[*id as usize];
                    }
                }
            });
        });
        unsafe { ids.set_len(n_atoms) };
        ids
    };
    (pool, ids)
}

#[cfg(feature = "parallel")]
fn fill_stream_chunks(
    bytes: &[u8],
    n_atoms: usize,
    specs: &[ColumnSpec],
    frame_cell: [f64; 6],
    chunks: &[(usize, usize)],
    batches: Option<&std::sync::mpsc::SyncSender<SpeciesBatch>>,
) -> Option<XyzTables> {
    let mut positions = Vec::<f64>::with_capacity(n_atoms.saturating_mul(3));
    let mut mass_slot = None;
    let mut extra_at = vec![None; specs.len()];
    let mut extras: Vec<Vec<f64>> = Vec::new();
    for (index, spec) in specs.iter().enumerate() {
        if spec.name == "masses" || spec.name == "mass" {
            mass_slot = Some(index);
        } else if index > 0 && spec.name != "pos" && spec.kind != b'S' {
            extra_at[index] = Some(extras.len());
            extras.push(Vec::with_capacity(n_atoms.saturating_mul(spec.width)));
        }
    }
    let mut masses = if mass_slot.is_some() {
        Vec::with_capacity(n_atoms)
    } else {
        Vec::new()
    };
    let pos_ptr = positions.as_mut_ptr() as usize;
    let mass_ptr = masses.as_mut_ptr() as usize;
    let extra_ptrs: Vec<usize> = (0..specs.len())
        .map(|index| {
            extra_at[index]
                .map(|extra| extras[extra].as_mut_ptr() as usize)
                .unwrap_or(0)
        })
        .collect();
    let mut slots: Vec<Option<(Vec<String>, Vec<u32>)>> = (0..chunks.len()).map(|_| None).collect();
    let slots_ptr = slots.as_mut_ptr() as usize;
    let extra_ptrs = extra_ptrs.as_slice();
    crate::parser::on_pool(chunks.len().max(1), || {
        use rayon::prelude::*;
        (0..chunks.len()).into_par_iter().for_each(|worker| {
            let (start, nrows) = chunks[worker];
            let atom0 = start_atom(chunks, worker);
            let mut pool = Vec::new();
            let mut keys = Vec::new();
            let slots = stream_slots(specs, pos_ptr, mass_ptr, extra_ptrs);
            let mut ids = Vec::with_capacity(nrows);
            let mut pos = start;
            for offset in 0..nrows {
                let (next, line) = match line_span(bytes, pos) {
                    Some(pair) => pair,
                    None => return,
                };
                pos = next;
                if !write_stream_line(line, &slots, &mut pool, &mut keys, &mut ids, atom0 + offset)
                {
                    return;
                }
            }
            unsafe {
                *(slots_ptr as *mut Option<(Vec<String>, Vec<u32>)>).add(worker) =
                    Some((pool, ids));
            }
        });
    });
    let mut worker_species = Vec::with_capacity(slots.len());
    for slot in slots {
        worker_species.push(slot?);
    }
    if batches.is_some() {
        for (worker, (local_pool, local_ids)) in worker_species.iter().enumerate() {
            let chunk = if local_pool.len() == 1 {
                SpeciesChunk::Uniform {
                    symbol: local_pool[0].clone(),
                    atoms: local_ids.len(),
                }
            } else {
                SpeciesChunk::Mixed {
                    pool: local_pool.clone(),
                    ids: local_ids.clone(),
                }
            };
            emit_species(batches, worker as u16, 0, &chunk);
        }
    }
    unsafe {
        positions.set_len(n_atoms * 3);
        if mass_slot.is_some() {
            masses.set_len(n_atoms);
        }
        for (index, spec) in specs.iter().enumerate() {
            if let Some(extra) = extra_at[index] {
                extras[extra].set_len(n_atoms * spec.width);
            }
        }
    }
    let mut pool = Vec::new();
    let mut maps = Vec::with_capacity(worker_species.len());
    let mut locals = Vec::with_capacity(worker_species.len());
    for (local_pool, local_ids) in worker_species {
        let mut map = Vec::with_capacity(local_pool.len());
        for symbol in &local_pool {
            map.push(intern_symbol(&mut pool, symbol.as_bytes()));
        }
        maps.push(map);
        locals.push(local_ids);
    }
    // One symbol in the whole frame: every local id is that symbol.
    // Remapping a million ids on this thread was the alloy tail.
    let ids = if pool.len() <= 1 {
        vec![0u32; n_atoms]
    } else {
        let mut ids = Vec::<u32>::with_capacity(n_atoms);
        let ptr = ids.as_mut_ptr() as usize;
        let mut spans = Vec::with_capacity(locals.len());
        let mut base = 0usize;
        for local in &locals {
            spans.push(base);
            base += local.len();
        }
        crate::parser::on_pool(locals.len().max(1), || {
            use rayon::prelude::*;
            (0..locals.len()).into_par_iter().for_each(|worker| {
                let map = &maps[worker];
                let local = &locals[worker];
                let start = spans[worker];
                for (offset, id) in local.iter().enumerate() {
                    unsafe {
                        *((ptr as *mut u32).add(start + offset)) = map[*id as usize];
                    }
                }
            });
        });
        unsafe { ids.set_len(n_atoms) };
        ids
    };
    if mass_slot.is_none() {
        masses = vec![f64::NAN; n_atoms];
    }
    let mut columns = Vec::with_capacity(specs.len());
    for (index, spec) in specs.iter().enumerate() {
        let real = if spec.kind == b'S' || spec.name == "pos" || Some(index) == mass_slot {
            Vec::new()
        } else if let Some(extra) = extra_at[index] {
            std::mem::take(&mut extras[extra])
        } else {
            Vec::new()
        };
        columns.push(XyzColumn {
            name: spec.name.clone(),
            kind: spec.kind,
            width: spec.width,
            text: Vec::new(),
            real,
        });
    }
    Some(XyzTables {
        n_frames: 1,
        n_atoms,
        positions,
        masses,
        cell: frame_cell.to_vec(),
        species: Vec::new(),
        uniform_species: None,
        species_pool: pool,
        species_ids: ids,
        columns,
    })
}

#[cfg(feature = "parallel")]
fn start_atom(chunks: &[(usize, usize)], worker: usize) -> usize {
    chunks.iter().take(worker).map(|(_, nrows)| *nrows).sum()
}

#[cfg(feature = "parallel")]
struct StreamSlot {
    width: usize,
    base: usize,
    /// 0 position, 1 mass, 2 other real column.
    mode: u8,
}

#[cfg(feature = "parallel")]
fn stream_slots(
    specs: &[ColumnSpec],
    pos_ptr: usize,
    mass_ptr: usize,
    extra_ptrs: &[usize],
) -> Vec<StreamSlot> {
    let mut slots = Vec::with_capacity(specs.len());
    for (index, spec) in specs.iter().enumerate().skip(1) {
        if spec.name == "pos" {
            slots.push(StreamSlot {
                width: spec.width,
                base: pos_ptr,
                mode: 0,
            });
        } else if spec.name == "masses" || spec.name == "mass" {
            slots.push(StreamSlot {
                width: spec.width,
                base: mass_ptr,
                mode: 1,
            });
        } else {
            slots.push(StreamSlot {
                width: spec.width,
                base: extra_ptrs.get(index).copied().unwrap_or(0),
                mode: 2,
            });
        }
    }
    slots
}

/// First eight bytes plus the length. Chemical symbols fit, so the key
/// compare does not look at the stored string.
#[cfg(feature = "parallel")]
#[inline(always)]
fn intern_packed(pool: &mut Vec<String>, keys: &mut Vec<u64>, token: &[u8]) -> u32 {
    if token.len() > 8 || std::str::from_utf8(token).is_err() {
        let before = pool.len();
        let id = intern_symbol(pool, token);
        if pool.len() != before {
            keys.push(!0);
        }
        return id;
    }
    let mut packed = (token.len() as u64) << 56;
    for (index, byte) in token.iter().enumerate() {
        packed |= (*byte as u64) << (8 * index);
    }
    for (index, key) in keys.iter().enumerate() {
        if *key == packed {
            return index as u32;
        }
    }
    keys.push(packed);
    pool.push(String::from_utf8_lossy(token).into_owned());
    (pool.len() - 1) as u32
}

#[cfg(feature = "parallel")]
#[inline(always)]
fn write_stream_line(
    line: &[u8],
    slots: &[StreamSlot],
    pool: &mut Vec<String>,
    keys: &mut Vec<u64>,
    ids: &mut Vec<u32>,
    atom: usize,
) -> bool {
    let mut index = 0usize;
    while index < line.len() && (line[index] == b' ' || line[index] == b'\t') {
        index += 1;
    }
    let start = index;
    while index < line.len() && line[index] != b' ' && line[index] != b'\t' {
        index += 1;
    }
    if start == index {
        return false;
    }
    ids.push(intern_packed(pool, keys, &line[start..index]));
    for slot in slots {
        for k in 0..slot.width {
            let Some(value) = next_number_fast(line, &mut index) else {
                return false;
            };
            if slot.base == 0 {
                continue;
            }
            let at = match slot.mode {
                0 => atom * 3 + k,
                1 => atom,
                _ => atom * slot.width + k,
            };
            unsafe {
                *((slot.base as *mut f64).add(at)) = value;
            }
        }
    }
    while index < line.len() && (line[index] == b' ' || line[index] == b'\t') {
        index += 1;
    }
    index == line.len()
}

fn tables_serial(bytes: &[u8]) -> Result<XyzTables, ConvertError> {
    // One pass for species plus real columns, including mixed symbols and
    // a comment that changes every frame. The uniform-symbol walker is not
    // used: a file of one element must take the same path as an alloy.
    if let Some(tables) = tables_stream(bytes) {
        return Ok(tables);
    }
    tables_general(bytes)
}

const POW10: [f64; 19] = [
    1.0,
    10.0,
    100.0,
    1_000.0,
    10_000.0,
    100_000.0,
    1_000_000.0,
    10_000_000.0,
    100_000_000.0,
    1_000_000_000.0,
    10_000_000_000.0,
    100_000_000_000.0,
    1_000_000_000_000.0,
    10_000_000_000_000.0,
    100_000_000_000_000.0,
    1_000_000_000_000_000.0,
    10_000_000_000_000_000.0,
    100_000_000_000_000_000.0,
    1_000_000_000_000_000_000.0,
];

/// `species:S:1` followed by real columns. Symbols are interned. Numeric
/// columns are written straight into their arrays. A layout this does not
/// understand returns `None` and the general scanner runs.
fn tables_stream(bytes: &[u8]) -> Option<XyzTables> {
    let mut cursor = 0usize;
    let mut specs: Vec<ColumnSpec> = Vec::new();
    let mut props: &[u8] = b"";
    let mut n_atoms = 0usize;
    let mut positions = Vec::new();
    let mut masses = Vec::new();
    let mut mass_slot: Option<usize> = None;
    let mut pos_slot: Option<usize> = None;
    let mut extras: Vec<Vec<f64>> = Vec::new();
    let mut extra_slot: Vec<Option<usize>> = Vec::new();
    let mut pool = Vec::new();
    let mut ids = Vec::new();
    let mut cell = Vec::new();
    let mut n_frames = 0usize;
    while cursor < bytes.len() {
        let (line_end, line) = line_span(bytes, cursor)?;
        let count_line = trim(line);
        if count_line.is_empty() {
            cursor = line_end;
            continue;
        }
        let count = usize_count(parse_f64(count_line).ok()?)?;
        if count == 0 || count > bytes.len().saturating_sub(line_end) {
            return None;
        }
        let (comment_end, comment) = line_span(bytes, line_end)?;
        let properties = quoted_after(comment, b"Properties=")?;
        let lattice = quoted_after(comment, b"Lattice=")?;
        let frame_cell = lattice_cell(lattice, n_frames).ok()?;
        if n_frames == 0 {
            specs = property_columns(properties).ok()?;
            if !stream_layout(&specs) {
                return None;
            }
            props = properties;
            n_atoms = count;
            extra_slot = vec![None; specs.len()];
            let mut extra_index = 0usize;
            for (index, spec) in specs.iter().enumerate() {
                if spec.name == "pos" {
                    pos_slot = Some(index);
                } else if spec.name == "masses" || spec.name == "mass" {
                    mass_slot = Some(index);
                } else if spec.kind != b'S' {
                    extra_slot[index] = Some(extra_index);
                    extras.push(Vec::new());
                    extra_index += 1;
                }
            }
            positions.reserve(count.saturating_mul(3));
            if mass_slot.is_some() {
                masses.reserve(count);
            }
            ids.reserve(count);
        } else if count != n_atoms || properties != props {
            return None;
        }
        cell.extend_from_slice(&frame_cell);
        cursor = comment_end;
        for _ in 0..count {
            let (next, line) = line_span(bytes, cursor)?;
            cursor = next;
            if !push_stream_atom(
                line,
                &specs,
                StreamCols {
                    pool: &mut pool,
                    ids: &mut ids,
                    positions: &mut positions,
                    masses: &mut masses,
                    extras: &mut extras,
                },
                mass_slot,
                &extra_slot,
            ) {
                return None;
            }
        }
        n_frames += 1;
    }
    if n_frames == 0 || pos_slot.is_none() {
        return None;
    }
    let n = n_frames * n_atoms;
    if positions.len() != n * 3 || ids.len() != n {
        return None;
    }
    if mass_slot.is_some() && masses.len() != n {
        return None;
    }
    if mass_slot.is_none() {
        masses = vec![f64::NAN; n];
    }
    let mut columns = Vec::with_capacity(specs.len());
    for (index, spec) in specs.iter().enumerate() {
        let real = if spec.kind == b'S' || Some(index) == pos_slot || Some(index) == mass_slot {
            Vec::new()
        } else if let Some(extra) = extra_slot[index] {
            std::mem::take(&mut extras[extra])
        } else {
            Vec::new()
        };
        columns.push(XyzColumn {
            name: spec.name.clone(),
            kind: spec.kind,
            width: spec.width,
            text: Vec::new(),
            real,
        });
    }
    Some(XyzTables {
        n_frames,
        n_atoms,
        positions,
        masses,
        cell,
        species: Vec::new(),
        uniform_species: None,
        species_pool: pool,
        species_ids: ids,
        columns,
    })
}

/// The parallel stream writer matches the serial scan for one `pos`
/// column of width 3 and mass columns of width 1.
///
/// A wider mass column is stored in full by the general scanner. The
/// stream writer keeps the last component, in the one-value mass slot.
/// A second `pos` column stays in the column table on the general scanner.
/// The stream writer overwrites the position slab and leaves that column
/// empty.
#[cfg(feature = "parallel")]
fn parallel_stream_columns(specs: &[ColumnSpec]) -> bool {
    let mut pos = 0usize;
    for spec in specs {
        if spec.name == "pos" {
            if spec.width != 3 {
                return false;
            }
            pos += 1;
        } else if (spec.name == "mass" || spec.name == "masses") && spec.width != 1 {
            return false;
        }
    }
    pos == 1
}

fn stream_layout(specs: &[ColumnSpec]) -> bool {
    if specs.is_empty()
        || specs[0].name != "species"
        || specs[0].kind != b'S'
        || specs[0].width != 1
    {
        return false;
    }
    specs[1..]
        .iter()
        .all(|spec| spec.kind == b'R' || spec.kind == b'I')
}

struct StreamCols<'a> {
    pool: &'a mut Vec<String>,
    ids: &'a mut Vec<u32>,
    positions: &'a mut Vec<f64>,
    masses: &'a mut Vec<f64>,
    extras: &'a mut [Vec<f64>],
}

fn push_stream_atom(
    line: &[u8],
    specs: &[ColumnSpec],
    cols: StreamCols<'_>,
    mass_slot: Option<usize>,
    extra_slot: &[Option<usize>],
) -> bool {
    let StreamCols {
        pool,
        ids,
        positions,
        masses,
        extras,
    } = cols;
    let mut index = 0usize;
    while index < line.len() && (line[index] == b' ' || line[index] == b'\t') {
        index += 1;
    }
    let start = index;
    while index < line.len() && line[index] != b' ' && line[index] != b'\t' {
        index += 1;
    }
    if start == index {
        return false;
    }
    ids.push(intern_symbol(pool, &line[start..index]));
    for (slot, spec) in specs.iter().enumerate().skip(1) {
        for _ in 0..spec.width {
            let Some(value) = next_number_fast(line, &mut index) else {
                return false;
            };
            if spec.name == "pos" {
                positions.push(value);
            } else if Some(slot) == mass_slot {
                masses.push(value);
            } else if let Some(extra) = extra_slot[slot] {
                extras[extra].push(value);
            }
        }
    }
    while index < line.len() && (line[index] == b' ' || line[index] == b'\t') {
        index += 1;
    }
    index == line.len()
}

/// The stream parser. Eighteen digits still fit in the significand; the
/// nineteenth returns [`None`] so the general scanner reads that line.
/// A long fraction is rounded from the decimal digits after the loop.
#[inline(always)]
fn next_number_fast(line: &[u8], index: &mut usize) -> Option<f64> {
    let bytes = line;
    let mut i = *index;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    let number_at = i;
    let negative = if bytes[i] == b'-' {
        i += 1;
        true
    } else if bytes[i] == b'+' {
        i += 1;
        false
    } else {
        false
    };
    if i >= bytes.len() || !bytes[i].is_ascii_digit() {
        return None;
    }
    let mut magnitude: u64 = 0;
    let mut places = 0u32;
    loop {
        if i >= bytes.len() {
            break;
        }
        let byte = bytes[i];
        if byte.is_ascii_digit() {
            if places >= 18 {
                return None;
            }
            magnitude = magnitude * 10 + (byte - b'0') as u64;
            places += 1;
            i += 1;
        } else if byte == b'.' {
            i += 1;
            let mut scale = 0u32;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                if places >= 18 {
                    return None;
                }
                magnitude = magnitude * 10 + (bytes[i] - b'0') as u64;
                places += 1;
                scale += 1;
                i += 1;
            }
            if !ends_at_boundary(bytes, i) {
                return None;
            }
            // A significand that fits in 53 bits casts exactly, and the
            // power of ten is exact, so one division matches `str::parse`.
            // A long fraction (15 or more digits after the point) is the
            // shape of the slow files, so that test is uniform there and
            // never fires on a short fraction. A huge integer part with a
            // short fraction is caught by the significand instead.
            if scale >= 15 || magnitude > (1u64 << 53) {
                return finish_long_fraction(
                    bytes, number_at, index, negative, magnitude, scale, i,
                );
            }
            let value = magnitude as f64 / POW10[scale as usize];
            *index = i;
            return Some(if negative { -value } else { value });
        } else if byte == b'e' || byte == b'E' {
            let (value, consumed) =
                fast_float2::parse_partial::<f64, _>(&bytes[number_at..]).ok()?;
            if !value.is_finite() || !ends_at_boundary(&bytes[number_at..], consumed) {
                return None;
            }
            *index = number_at + consumed;
            return Some(value);
        } else {
            break;
        }
    }
    if !ends_at_boundary(bytes, i) {
        return None;
    }
    *index = i;
    let value = magnitude as f64;
    Some(if negative { -value } else { value })
}

/// Same bits as [`next_number_fast`] for a short token. A token of 19 or
/// more digits, which the fast scanner refuses, is read here instead.
#[cfg(test)]
fn next_number(line: &[u8], index: &mut usize) -> Option<f64> {
    let saved = *index;
    if let Some(value) = next_number_fast(line, index) {
        return Some(value);
    }
    *index = saved;
    let mut start = saved;
    while start < line.len() && (line[start] == b' ' || line[start] == b'\t') {
        start += 1;
    }
    if !has_at_least_n_digits(&line[start..], 19) {
        return None;
    }
    next_number_slow(line, start, index)
}

#[cfg(test)]
fn has_at_least_n_digits(bytes: &[u8], n: u32) -> bool {
    let mut digits = 0u32;
    for &byte in bytes {
        if byte == b' ' || byte == b'\t' || byte == b'\n' || byte == b'\r' {
            break;
        }
        if byte.is_ascii_digit() {
            digits += 1;
            if digits >= n {
                return true;
            }
        }
    }
    false
}

/// Fraction whose cast would round before the division.
///
/// Out of line and cold, so the digit loop of a short fraction does not
/// carry this body. A long file pays one call per value.
#[cold]
#[inline(never)]
fn finish_long_fraction(
    bytes: &[u8],
    number_at: usize,
    index: &mut usize,
    negative: bool,
    magnitude: u64,
    scale: u32,
    end: usize,
) -> Option<f64> {
    let exp = -(scale as i32);
    if let Some(value) = crate::fast_dec::f64_from_parts(negative, magnitude, exp) {
        *index = end;
        return Some(value);
    }
    next_number_slow(bytes, number_at, index)
}

/// A token the product step cannot round, or one with 19 or more digits.
/// `fast_float2` matches `str::parse`, and a token that does not end at the
/// end of the field or at whitespace is refused.
#[inline(never)]
#[cold]
fn next_number_slow(bytes: &[u8], number_at: usize, index: &mut usize) -> Option<f64> {
    let (value, consumed) = fast_float2::parse_partial::<f64, _>(&bytes[number_at..]).ok()?;
    if !value.is_finite() || !ends_at_boundary(&bytes[number_at..], consumed) {
        return None;
    }
    *index = number_at + consumed;
    Some(value)
}

fn line_span(bytes: &[u8], start: usize) -> Option<(usize, &[u8])> {
    if start >= bytes.len() {
        return None;
    }
    let end = start + memchr::memchr(b'\n', &bytes[start..]).unwrap_or(bytes.len() - start);
    let mut line_end = end;
    if line_end > start && bytes[line_end - 1] == b'\r' {
        line_end -= 1;
    }
    let next = if end < bytes.len() { end + 1 } else { end };
    Some((next, &bytes[start..line_end]))
}

/// Symbol, xyz, and the optional mass. A NaN or infinite number is kept and
/// a field after the last column is ignored, as in the one-worker reader.
/// `None` means the line is malformed: a number is missing or is not a
/// whole token.
fn species_pos_fields(line: &[u8], nfloat: usize) -> Option<(&[u8], [f64; 3], Option<f64>)> {
    let mut i = 0usize;
    while i < line.len() && line[i].is_ascii_whitespace() {
        i += 1;
    }
    let sym_start = i;
    while i < line.len() && !line[i].is_ascii_whitespace() {
        i += 1;
    }
    if sym_start == i || line[sym_start..i].contains(&b'"') {
        return None;
    }
    let sym = &line[sym_start..i];
    let mut xyz = [0.0f64; 3];
    for slot in &mut xyz {
        *slot = next_float(line, &mut i)?;
    }
    let mass = if nfloat == 4 {
        Some(next_float(line, &mut i)?)
    } else {
        None
    };
    Some((sym, xyz, mass))
}

fn next_float(line: &[u8], i: &mut usize) -> Option<f64> {
    while *i < line.len() && line[*i].is_ascii_whitespace() {
        *i += 1;
    }
    if *i >= line.len() {
        return None;
    }
    let (value, consumed) = fast_float2::parse_partial::<f64, _>(&line[*i..]).ok()?;
    if consumed == 0 {
        return None;
    }
    let boundary = *i + consumed == line.len() || line[*i + consumed].is_ascii_whitespace();
    if !boundary {
        return None;
    }
    *i += consumed;
    Some(value)
}

fn tables_general(bytes: &[u8]) -> Result<XyzTables, ConvertError> {
    let mut cell = Vec::new();
    let mut columns: Vec<XyzColumn> = Vec::new();
    let mut specs: Vec<ColumnSpec> = Vec::new();
    let mut pool = Vec::new();
    let mut ids = Vec::new();
    let mut cursor = 0usize;
    let mut n_atoms = 0;
    let mut n_frames = 0;
    while cursor < bytes.len() {
        let Some((next, line)) = line_span(bytes, cursor) else {
            break;
        };
        cursor = next;
        let count_line = trim(line);
        if count_line.is_empty() {
            continue;
        }
        let count = usize_count(parse_f64(count_line)?).ok_or("atoms")?;
        // Each atom is at least one byte. A count larger than the file
        // cannot be allocated.
        if count > bytes.len() {
            return Err("atoms".into());
        }
        let Some((next, comment)) = line_span(bytes, cursor) else {
            return Err("comment".into());
        };
        cursor = next;
        let lattice = quoted_after(comment, b"Lattice=").ok_or("lattice")?;
        let properties = quoted_after(comment, b"Properties=").ok_or("properties")?;
        let frame_specs = property_columns(properties)?;
        let frame_cell = lattice_cell(lattice, n_frames)?;
        if n_frames == 0 {
            // Numeric lanes are reserved up front. More lanes than bytes
            // in the file cannot be filled, and the reservation would be
            // the size that used to abort.
            let mut slots = 0usize;
            for spec in &frame_specs {
                if spec.kind == b'S' {
                    continue;
                }
                let lane = count.checked_mul(spec.width.max(1)).ok_or("atoms")?;
                slots = slots.checked_add(lane).ok_or("atoms")?;
            }
            if slots > bytes.len() {
                return Err("atoms".into());
            }
            columns = frame_specs
                .iter()
                .map(|spec| XyzColumn {
                    name: spec.name.clone(),
                    kind: spec.kind,
                    width: spec.width,
                    text: Vec::new(),
                    real: if spec.kind == b'S' {
                        Vec::new()
                    } else {
                        Vec::with_capacity(count.saturating_mul(spec.width.max(1)))
                    },
                })
                .collect();
            specs = frame_specs;
            n_atoms = count;
            ids.reserve(count);
        } else if count != n_atoms
            || frame_specs.len() != specs.len()
            || frame_specs.iter().zip(specs.iter()).any(|(left, right)| {
                left.name != right.name || left.kind != right.kind || left.width != right.width
            })
        {
            return Err("properties".into());
        }
        for index in 0..count {
            let Some((next, line)) = line_span(bytes, cursor) else {
                return Err("atoms".into());
            };
            cursor = next;
            if let Err(err) = push_atom(line, &specs, &mut columns, &mut pool, &mut ids) {
                // A short frame reports "atoms" before a bad token on the
                // lines that do exist, matching the line-count check.
                let mut seen = index + 1;
                let mut probe = cursor;
                while seen < count && probe < bytes.len() {
                    if let Some(rel) = memchr::memchr(b'\n', &bytes[probe..]) {
                        seen += 1;
                        probe += rel + 1;
                    } else if probe < bytes.len() {
                        seen += 1;
                        break;
                    } else {
                        break;
                    }
                }
                if seen < count {
                    return Err("atoms".into());
                }
                return Err(err.into());
            }
        }
        cell.extend_from_slice(&frame_cell);
        n_frames += 1;
    }
    if n_frames == 0 {
        return Err("no frames".into());
    }
    let mut positions = Vec::new();
    let mut masses = vec![f64::NAN; n_frames * n_atoms];
    let mut species = Vec::new();
    for column in &columns {
        if column.name == "pos" {
            positions.clone_from(&column.real);
        } else if column.name == "masses" || column.name == "mass" {
            if column.width == 1 {
                masses.clone_from(&column.real);
            }
        } else if column.name == "species" && column.width == 1 && pool.is_empty() {
            species.clone_from(&column.text);
        }
    }
    if species.is_empty() && pool.is_empty() {
        species = vec![String::new(); n_frames * n_atoms];
    }
    if positions.len() != n_frames * n_atoms * 3 {
        return Err("pos".into());
    }
    Ok(XyzTables {
        n_frames,
        n_atoms,
        positions,
        masses,
        cell,
        species,
        uniform_species: None,
        species_pool: pool,
        species_ids: ids,
        columns,
    })
}

pub fn tables_from_extxyz_path(path: &Path) -> Result<XyzTables, ConvertError> {
    let bytes = crate::fsclass::read_file(path).map_err(|_| "read".to_string())?;
    tables_from_extxyz_bytes(&bytes)
}

fn format_number(value: f64) -> String {
    let mut buf = Vec::new();
    push_number(&mut buf, value);
    String::from_utf8(buf).unwrap_or_else(|_| "nan".to_string())
}

/// `format!("{value}")`, written straight into `out`. NaN stays `nan`.
pub fn append_extxyz_number(out: &mut Vec<u8>, value: f64) {
    push_number(out, value);
}

fn push_number(out: &mut Vec<u8>, value: f64) {
    if value.is_nan() {
        out.extend_from_slice(b"nan");
        return;
    }
    if !value.is_finite() {
        let _ = write!(AppendBuf(out), "{value}");
        return;
    }
    out.reserve(24);
    let n = unsafe { ryu::raw::format64(value, out.as_mut_ptr().add(out.len())) };
    unsafe { out.set_len(out.len() + n) };
}

struct AppendBuf<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for AppendBuf<'_> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

fn cos_sin(degrees: f64) -> (f64, f64) {
    if (degrees - 90.0).abs() < 1e-8 {
        return (0.0, 1.0);
    }
    if degrees.abs() < 1e-8 {
        return (1.0, 0.0);
    }
    if (degrees - 180.0).abs() < 1e-8 {
        return (-1.0, 0.0);
    }
    let radians = degrees.to_radians();
    (radians.cos(), radians.sin())
}

pub fn lattice_from_cell(cell: &[f64]) -> Result<[f64; 9], ConvertError> {
    if cell.len() < 6 {
        return Err("cell".into());
    }
    crate::types::check_cellpar_finite(&cell[..6])?;
    let (a, b, c) = (cell[0], cell[1], cell[2]);
    let (cos_a, _sin_a) = cos_sin(cell[3]);
    let (cos_b, _sin_b) = cos_sin(cell[4]);
    let (cos_g, sin_g) = cos_sin(cell[5]);
    let bx = b * cos_g;
    let by = b * sin_g;
    let cx = c * cos_b;
    let cy = if sin_g.abs() < 1e-15 {
        0.0
    } else {
        c * (cos_a - cos_b * cos_g) / sin_g
    };
    let cz2 = c * c - cx * cx - cy * cy;
    let cz = if cz2 > 0.0 { cz2.sqrt() } else { 0.0 };
    let lattice = [a, 0.0, 0.0, bx, by, 0.0, cx, cy, cz];
    if let Some(index) = lattice.iter().position(|value| !value.is_finite()) {
        return Err(non_finite_lattice(
            &format!("Lattice[{index}]"),
            lattice[index],
        ));
    }
    Ok(lattice)
}

/// Refuse the first non-finite value of the first `n_frames` cell rows,
/// naming its field and frame, before any frame is formatted.
fn check_cells(cell: &[f64], n_frames: usize) -> Result<(), ConvertError> {
    let used = n_frames.saturating_mul(6).min(cell.len());
    Ok(crate::types::check_cell_rows(&cell[..used])?)
}

/// One per-atom column the writer can format without taking ownership.
pub trait ExtxyzSource {
    fn column_name(&self) -> &str;
    fn column_kind(&self) -> u8;
    fn column_width(&self) -> usize;
    fn write_fields(&self, base: usize, out: &mut Vec<u8>);
}

impl ExtxyzSource for XyzColumn {
    fn column_name(&self) -> &str {
        &self.name
    }

    fn column_kind(&self) -> u8 {
        self.kind
    }

    fn column_width(&self) -> usize {
        self.width
    }

    fn write_fields(&self, base: usize, out: &mut Vec<u8>) {
        for slot in 0..self.width {
            if slot > 0 {
                out.push(b' ');
            }
            if self.kind == b'S' {
                out.extend_from_slice(self.text[base + slot].as_bytes());
            } else {
                push_number(out, self.real[base + slot]);
            }
        }
    }
}

/// Write species, the lattice, `pbc`, and every per-atom column.
///
/// `columns` are borrowed. The only large buffer this allocates is the
/// output text.
pub fn extxyz_bytes(
    n_frames: usize,
    n_atoms: usize,
    cell: &[f64],
    columns: &[&(dyn ExtxyzSource + Sync)],
) -> Result<Vec<u8>, ConvertError> {
    extxyz_bytes_with_threads(n_frames, n_atoms, cell, columns, 1)
}

/// [`extxyz_bytes`] with each frame run formatted on its own thread.
///
/// The runs are concatenated in frame order, so the bytes match one
/// serial [`extxyz_bytes`] call. `workers < 2` formats on the calling thread.
pub fn extxyz_bytes_with_threads(
    n_frames: usize,
    n_atoms: usize,
    cell: &[f64],
    columns: &[&(dyn ExtxyzSource + Sync)],
    workers: usize,
) -> Result<Vec<u8>, ConvertError> {
    let mut out = Vec::new();
    extxyz_append_with_threads(&mut out, n_frames, n_atoms, cell, columns, workers)?;
    Ok(out)
}

/// Append the bytes of [`extxyz_bytes_with_threads`] to `out`.
///
/// Appending consecutive runs of frames gives the bytes of one call over
/// all of them.
pub(crate) fn extxyz_append_with_threads(
    out: &mut Vec<u8>,
    n_frames: usize,
    n_atoms: usize,
    cell: &[f64],
    columns: &[&(dyn ExtxyzSource + Sync)],
    workers: usize,
) -> Result<(), ConvertError> {
    if n_frames == 0 || n_atoms == 0 || columns.is_empty() {
        return Err("frames".into());
    }
    if cell.len() < n_frames * 6 {
        return Err("cell".into());
    }
    check_cells(cell, n_frames)?;
    let properties = columns
        .iter()
        .map(|column| {
            format!(
                "{}:{}:{}",
                column.column_name(),
                column.column_kind() as char,
                column.column_width()
            )
        })
        .collect::<Vec<_>>()
        .join(":");
    if workers >= 2 && n_frames == 1 && n_atoms >= 4096 {
        let lattice = lattice_from_cell(&cell[..6])?;
        let lattice_text = lattice
            .iter()
            .map(|value| format_number(*value))
            .collect::<Vec<_>>()
            .join(" ");
        let header = format!(
            "{n_atoms}\nLattice=\"{lattice_text}\" Properties={properties} pbc=\"T T T\"\n"
        );
        let chunk = n_atoms.div_ceil(workers);
        // Each worker owns its buffer. A `&mut Vec` into one shared
        // allocation false-shares the length word on every digit.
        let parts = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for worker in 0..workers {
                let from = worker * chunk;
                if from >= n_atoms {
                    break;
                }
                let to = (from + chunk).min(n_atoms);
                handles.push(scope.spawn(move || {
                    let mut part = Vec::with_capacity((to - from).saturating_mul(64));
                    for atom in from..to {
                        for (index, column) in columns.iter().enumerate() {
                            if index > 0 {
                                part.push(b' ');
                            }
                            let base = atom * column.column_width();
                            column.write_fields(base, &mut part);
                        }
                        part.push(b'\n');
                    }
                    part
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap_or_default())
                .collect::<Vec<_>>()
        });
        let total: usize = parts.iter().map(|part| part.len()).sum();
        out.reserve(header.len() + total);
        out.extend_from_slice(header.as_bytes());
        for part in parts {
            out.extend_from_slice(&part);
        }
        return Ok(());
    }
    if workers >= 2 && n_frames >= 2 {
        let chunk = n_frames.div_ceil(workers).max(1);
        let mut parts: Vec<Vec<u8>> = (0..workers).map(|_| Vec::new()).collect();
        let error = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for worker in 0..workers {
                let from = worker * chunk;
                if from >= n_frames {
                    break;
                }
                let to = (from + chunk).min(n_frames);
                let properties = properties.as_str();
                handles.push(scope.spawn(move || {
                    format_extxyz_range(from, to, n_atoms, cell, columns, properties)
                }));
            }
            for (index, handle) in handles.into_iter().enumerate() {
                match handle.join() {
                    Ok(Ok(buf)) => parts[index] = buf,
                    Ok(Err(err)) => return Err(err),
                    Err(_) => return Err("write".into()),
                }
            }
            Ok(())
        });
        error?;
        let total: usize = parts.iter().map(|part| part.len()).sum();
        let start = out.len();
        out.reserve(total);
        if total > 0 {
            let dest = unsafe { out.as_mut_ptr().add(start) } as usize;
            std::thread::scope(|scope| {
                let mut at = 0usize;
                for part in &parts {
                    let n = part.len();
                    if n == 0 {
                        continue;
                    }
                    let src = part.as_ptr() as usize;
                    let offset = at;
                    scope.spawn(move || unsafe {
                        std::ptr::copy_nonoverlapping(
                            src as *const u8,
                            (dest + offset) as *mut u8,
                            n,
                        );
                    });
                    at += n;
                }
            });
            // SAFETY: the copies covered `total` disjoint bytes after `start`.
            unsafe { out.set_len(start + total) };
        }
        return Ok(());
    }
    out.reserve(n_frames.saturating_mul(n_atoms).saturating_mul(64));
    for frame in 0..n_frames {
        push_frame_header(out, n_atoms, &cell[frame * 6..frame * 6 + 6], &properties)?;
        for atom in 0..n_atoms {
            for (index, column) in columns.iter().enumerate() {
                if index > 0 {
                    out.push(b' ');
                }
                let base = (frame * n_atoms + atom) * column.column_width();
                column.write_fields(base, out);
            }
            out.push(b'\n');
        }
    }
    Ok(())
}

/// Format one wide frame into `path`, overlapping the file copy with formatting.
///
/// Seven cores format atom ranges into private buffers. The calling
/// core writes those buffers in order, so the copy is not a second pass
/// after every digit is done.
pub fn extxyz_path_with_threads(
    path: &std::path::Path,
    n_frames: usize,
    n_atoms: usize,
    cell: &[f64],
    columns: &[&(dyn ExtxyzSource + Sync)],
    workers: usize,
) -> Result<(), ConvertError> {
    if workers >= 2 && n_frames >= 2 {
        return write_frame_batches(path, n_frames, n_atoms, cell, columns, workers);
    }
    if !(workers >= 2 && n_frames == 1 && n_atoms >= 4096) {
        let bytes = extxyz_bytes_with_threads(n_frames, n_atoms, cell, columns, workers)?;
        return store(path, &bytes);
    }
    if cell.len() < 6 {
        return Err("cell".into());
    }
    check_cells(cell, 1)?;
    let properties = columns
        .iter()
        .map(|column| {
            format!(
                "{}:{}:{}",
                column.column_name(),
                column.column_kind() as char,
                column.column_width()
            )
        })
        .collect::<Vec<_>>()
        .join(":");
    let lattice = lattice_from_cell(&cell[..6])?;
    let lattice_text = lattice
        .iter()
        .map(|value| format_number(*value))
        .collect::<Vec<_>>()
        .join(" ");
    let header =
        format!("{n_atoms}\nLattice=\"{lattice_text}\" Properties={properties} pbc=\"T T T\"\n");
    let groups = workers.saturating_mul(4).max(workers);
    let chunk = n_atoms.div_ceil(groups).max(1);
    let nparts = n_atoms.div_ceil(chunk);
    replace_file(path, |file| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, Vec<u8>)>(2);
        let format_threads = workers.saturating_sub(1).max(1);
        let next_job = std::sync::atomic::AtomicUsize::new(0);
        let jobs = &next_job;
        std::thread::scope(|scope| {
            for _ in 0..format_threads {
                let tx = tx.clone();
                scope.spawn(move || {
                    loop {
                        let index = jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if index >= nparts {
                            break;
                        }
                        let from = index * chunk;
                        if from >= n_atoms {
                            break;
                        }
                        let to = (from + chunk).min(n_atoms);
                        let mut part = Vec::with_capacity((to - from).saturating_mul(64));
                        for atom in from..to {
                            for (slot, column) in columns.iter().enumerate() {
                                if slot > 0 {
                                    part.push(b' ');
                                }
                                column.write_fields(atom * column.column_width(), &mut part);
                            }
                            part.push(b'\n');
                        }
                        if tx.send((index, part)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);
            // Dropped on an early return, which ends a formatter blocked in `send`.
            let rx = rx;
            use std::io::Write;
            file.write_all(header.as_bytes())
                .map_err(|err| err.to_string())?;
            let mut next = 0usize;
            let mut pending = std::collections::BTreeMap::<usize, Vec<u8>>::new();
            while next < nparts {
                let (index, part) = rx.recv().map_err(|_| "write".to_string())?;
                pending.insert(index, part);
                while let Some(part) = pending.remove(&next) {
                    file.write_all(&part).map_err(|err| err.to_string())?;
                    next += 1;
                }
            }
            Ok(())
        })
    })
}

fn push_usize(out: &mut Vec<u8>, mut value: usize) {
    if value == 0 {
        out.push(b'0');
        return;
    }
    let mut buf = [0u8; 20];
    let mut at = buf.len();
    while value > 0 {
        at -= 1;
        buf[at] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    out.extend_from_slice(&buf[at..]);
}

/// Frame comment written straight into `out`. No per-frame `String`.
fn push_frame_header(
    out: &mut Vec<u8>,
    n_atoms: usize,
    cell: &[f64],
    properties: &str,
) -> Result<(), ConvertError> {
    let lattice = lattice_from_cell(cell)?;
    push_usize(out, n_atoms);
    out.extend_from_slice(b"\nLattice=\"");
    for (index, value) in lattice.iter().enumerate() {
        if index > 0 {
            out.push(b' ');
        }
        push_number(out, *value);
    }
    out.extend_from_slice(b"\" Properties=");
    out.extend_from_slice(properties.as_bytes());
    out.extend_from_slice(b" pbc=\"T T T\"\n");
    Ok(())
}

/// Many frames, batched. Each job formats a run of frames into one buffer.
/// There is no per-frame handshake. One core writes finished runs in order
/// while the other cores format the runs that follow.
fn write_frame_batches(
    path: &std::path::Path,
    n_frames: usize,
    n_atoms: usize,
    cell: &[f64],
    columns: &[&(dyn ExtxyzSource + Sync)],
    workers: usize,
) -> Result<(), ConvertError> {
    if cell.len() < n_frames * 6 {
        return Err("cell".into());
    }
    check_cells(cell, n_frames)?;
    let properties = columns
        .iter()
        .map(|column| {
            format!(
                "{}:{}:{}",
                column.column_name(),
                column.column_kind() as char,
                column.column_width()
            )
        })
        .collect::<Vec<_>>()
        .join(":");
    let groups = workers.saturating_mul(4).max(workers);
    let chunk = n_frames.div_ceil(groups).max(1);
    let nparts = n_frames.div_ceil(chunk);
    replace_file(path, |file| {
        let (tx, rx) = std::sync::mpsc::channel::<Result<(usize, Vec<u8>), ConvertError>>();
        let format_threads = workers.saturating_sub(1).max(1);
        let next_job = std::sync::atomic::AtomicUsize::new(0);
        let jobs = &next_job;
        let props = properties.as_str();
        std::thread::scope(|scope| {
            for _ in 0..format_threads {
                let tx = tx.clone();
                scope.spawn(move || {
                    loop {
                        let index = jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if index >= nparts {
                            break;
                        }
                        let from = index * chunk;
                        if from >= n_frames {
                            break;
                        }
                        let to = (from + chunk).min(n_frames);
                        let part = format_extxyz_range(from, to, n_atoms, cell, columns, props);
                        if tx.send(part.map(|buf| (index, buf))).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);
            use std::io::Write;
            let mut next = 0usize;
            let mut pending = std::collections::BTreeMap::<usize, Vec<u8>>::new();
            while next < nparts {
                let (index, part) = rx.recv().map_err(|_| "write".to_string())??;
                pending.insert(index, part);
                while let Some(part) = pending.remove(&next) {
                    file.write_all(&part).map_err(|err| err.to_string())?;
                    next += 1;
                }
            }
            Ok(())
        })
    })
}

fn format_extxyz_range(
    from: usize,
    to: usize,
    n_atoms: usize,
    cell: &[f64],
    columns: &[&(dyn ExtxyzSource + Sync)],
    properties: &str,
) -> Result<Vec<u8>, ConvertError> {
    let frames = to.saturating_sub(from);
    let mut out =
        Vec::with_capacity(frames.saturating_mul(n_atoms.saturating_mul(48).saturating_add(96)));
    for frame in from..to {
        push_frame_header(
            &mut out,
            n_atoms,
            &cell[frame * 6..frame * 6 + 6],
            properties,
        )?;
        for atom in 0..n_atoms {
            for (index, column) in columns.iter().enumerate() {
                if index > 0 {
                    out.push(b' ');
                }
                let base = (frame * n_atoms + atom) * column.column_width();
                column.write_fields(base, &mut out);
            }
            out.push(b'\n');
        }
    }
    Ok(out)
}

/// Write species, the lattice, `pbc`, and every per-atom column.
pub fn tables_to_extxyz_bytes(tables: &XyzTables) -> Result<Vec<u8>, ConvertError> {
    let mut species_text = None;
    if tables.species.is_empty() && !tables.species_ids.is_empty() {
        species_text = Some(
            tables
                .species_ids
                .iter()
                .map(|id| tables.species_pool[*id as usize].clone())
                .collect::<Vec<String>>(),
        );
    } else if let Some(symbol) = &tables.uniform_species {
        species_text = Some(vec![symbol.clone(); tables.n_frames * tables.n_atoms]);
    }
    let mut owned = tables.columns.clone();
    if let Some(text) = species_text
        && let Some(column) = owned.iter_mut().find(|column| column.name == "species")
        && column.text.is_empty()
    {
        column.text = text;
    }
    for column in &mut owned {
        if column.name == "pos" && column.real.is_empty() {
            column.real.clone_from(&tables.positions);
        } else if (column.name == "masses" || column.name == "mass") && column.real.is_empty() {
            column.real.clone_from(&tables.masses);
        }
    }
    let columns: Vec<&(dyn ExtxyzSource + Sync)> = owned
        .iter()
        .map(|column| column as &(dyn ExtxyzSource + Sync))
        .collect();
    extxyz_bytes(tables.n_frames, tables.n_atoms, &tables.cell, &columns)
}

fn replace_file(
    path: &Path,
    write: impl Fn(&mut fs::File) -> Result<(), ConvertError>,
) -> Result<(), ConvertError> {
    crate::writer::publish_or_truncate(path, |err| err.to_string().into(), write)
}

fn store(path: &Path, bytes: &[u8]) -> Result<(), ConvertError> {
    use std::io::Write;
    replace_file(path, |file| {
        Ok(file.write_all(bytes).map_err(|err| err.to_string())?)
    })
}

pub fn write_extxyz_path(path: &Path, tables: &XyzTables) -> Result<(), ConvertError> {
    let bytes = tables_to_extxyz_bytes(tables)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| "write".to_string())?;
    }
    store(path, &bytes).map_err(|_| "write".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The formatters are still blocked in `send` when the first write fails.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_ends_a_threaded_extxyz_write() {
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let n_atoms = 100_000;
            let pos = XyzColumn {
                name: "pos".into(),
                kind: b'R',
                width: 3,
                text: Vec::new(),
                real: vec![0.5; 3 * n_atoms],
            };
            let cell = [10.0, 10.0, 10.0, 90.0, 90.0, 90.0];
            let full = std::path::Path::new("/dev/full");
            done.send(
                extxyz_path_with_threads(full, 1, n_atoms, &cell, &[&pos], 8)
                    .map_err(|err| err.to_string()),
            )
        });
        let limit = std::time::Duration::from_secs(60);
        let result = wait.recv_timeout(limit).expect("the write returns");
        assert!(result.unwrap_err().contains("No space left"));
    }

    fn expanded_species(tables: &XyzTables) -> Vec<String> {
        if let Some(symbol) = &tables.uniform_species {
            return vec![symbol.clone(); tables.n_frames * tables.n_atoms];
        }
        if !tables.species_ids.is_empty() {
            return tables
                .species_ids
                .iter()
                .map(|id| tables.species_pool[*id as usize].clone())
                .collect();
        }
        tables.species.clone()
    }

    #[test]
    fn the_stream_matches_the_general_scanner_bit_for_bit() {
        let text = "\
3
Lattice=\"4.0 0.0 0.0 0.0 5.5 0.0 0.0 0.0 6.25\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"
Cu 0.1 0.2 0.3
Cu -1.25 2.5 3.125
Cu 1.0e-3 0.0 8.0
3
Lattice=\"4.0 0.0 0.0 0.0 5.5 0.0 0.0 0.0 6.25\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"
Cu 0.10000001 -0.0 1.0
Cu 2.0 3.0 4.0
Cu 5.5 6.5 7.5
";
        let fast = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let general = tables_general(text.as_bytes()).unwrap();
        assert_eq!(fast.n_frames, general.n_frames);
        assert_eq!(fast.n_atoms, general.n_atoms);
        assert_eq!(expanded_species(&fast), expanded_species(&general));
        assert_eq!(fast.cell.len(), general.cell.len());
        for (left, right) in fast.cell.iter().zip(general.cell.iter()) {
            assert_eq!(left.to_bits(), right.to_bits());
        }
        assert_eq!(fast.positions.len(), general.positions.len());
        for (left, right) in fast.positions.iter().zip(general.positions.iter()) {
            assert_eq!(left.to_bits(), right.to_bits(), "{left} vs {right}");
        }
        let parallel = tables_from_extxyz_bytes_with_threads(text.as_bytes(), 2).unwrap();
        assert_eq!(expanded_species(&parallel), expanded_species(&general));
        for (left, right) in parallel.positions.iter().zip(general.positions.iter()) {
            assert_eq!(left.to_bits(), right.to_bits(), "{left} vs {right}");
        }
        let mixed = "\
2
Lattice=\"1 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"
Cu 0.0 0.0 0.0
H 1.0 0.0 0.0
";
        let mixed_fast = tables_from_extxyz_bytes(mixed.as_bytes()).unwrap();
        let mixed_general = tables_general(mixed.as_bytes()).unwrap();
        assert_eq!(
            expanded_species(&mixed_fast),
            expanded_species(&mixed_general)
        );
        for (left, right) in mixed_fast
            .positions
            .iter()
            .zip(mixed_general.positions.iter())
        {
            assert_eq!(left.to_bits(), right.to_bits());
        }
    }

    #[test]
    fn a_mixed_frame_with_a_changing_comment_matches_on_one_and_many_threads() {
        let text = "\
3
Lattice=\"10 0 0 0 12 0 0 0 14\" Properties=species:S:1:pos:R:3:masses:R:1 energy=-1.5 step=3 pbc=\"T T T\"
Cu 1.25 -2.5 3.125 63.546
H 0.1 0.2 0.3 1.008
Ni 4.0 5.0 6.0 58.6934
3
Lattice=\"10.5 0 0 0 12 0 0 0 14\" Properties=species:S:1:pos:R:3:masses:R:1 energy=-2.25 step=4 pbc=\"T T T\"
Al 0.0 -0.0 1.0 26.9815385
Cu 2.0 3.0 4.0 63.546
H 1.0e-3 0.0 8.0 1.008
";
        let serial = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(text.as_bytes(), 2).unwrap();
        assert!(serial.uniform_species.is_none());
        let names = expanded_species(&serial);
        assert_eq!(
            names,
            ["Cu", "H", "Ni", "Al", "Cu", "H"].map(str::to_string)
        );
        assert_eq!(expanded_species(&parallel), expanded_species(&serial));
        assert_eq!(parallel.positions.len(), serial.positions.len());
        for (left, right) in parallel.positions.iter().zip(serial.positions.iter()) {
            assert_eq!(left.to_bits(), right.to_bits(), "{left} vs {right}");
        }
        for (left, right) in parallel.masses.iter().zip(serial.masses.iter()) {
            assert_eq!(left.to_bits(), right.to_bits(), "{left} vs {right}");
        }
        assert!((serial.cell[0] - 10.0).abs() < 1e-12);
        assert!((serial.cell[6] - 10.5).abs() < 1e-12);
    }

    #[test]
    fn a_single_element_with_the_campaign_columns_still_visits_every_atom() {
        // One element, the same property list as the 1e6 copper file.
        // `uniform_species` stays empty: the symbols are interned per atom,
        // and vel, id, and fixed match the general scanner bit for bit.
        let text = "\
2
Lattice=\"100.0 0 0 0 100.0 0 0 0 100.0\" Properties=species:S:1:pos:R:3:masses:R:1:vel:R:3:id:R:1:fixed:R:1 pbc=\"T T T\"
Cu 0.0 1.0 2.0 63.546 0.125000 -0.250000 0.500000 2 0
Cu 3.0 4.0 5.0 63.546 -0.125000 0.000000 -0.0 1.0e-3 7
2
Lattice=\"100.0 0 0 0 100.0 0 0 0 100.0\" Properties=species:S:1:pos:R:3:masses:R:1:vel:R:3:id:R:1:fixed:R:1 energy=-99.875 step=1 pbc=\"T T T\"
Ag 0.0 0.0 0.0 107.868 0.0 0.25 0.5 3 1
Au 1.0 0.0 0.0 196.967 0.125 0.0 0.0 4 4
";
        let got = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let general = tables_general(text.as_bytes()).unwrap();
        assert!(got.uniform_species.is_none());
        assert_eq!(got.species_ids.len(), got.n_frames * got.n_atoms);
        assert_eq!(expanded_species(&got), expanded_species(&general));
        for (left, right) in got.positions.iter().zip(&general.positions) {
            assert_eq!(left.to_bits(), right.to_bits());
        }
        for (left, right) in got.masses.iter().zip(&general.masses) {
            assert_eq!(left.to_bits(), right.to_bits());
        }
        for (left, right) in got.cell.iter().zip(&general.cell) {
            assert_eq!(left.to_bits(), right.to_bits());
        }
        for (left, right) in got.columns.iter().zip(&general.columns) {
            assert_eq!(left.name, right.name);
            if left.name == "species" || left.name == "pos" || left.name == "masses" {
                continue;
            }
            assert_eq!(left.real.len(), right.real.len(), "{}", left.name);
            for (a, b) in left.real.iter().zip(&right.real) {
                assert_eq!(a.to_bits(), b.to_bits(), "{} {a} vs {b}", left.name);
            }
        }
    }

    #[test]
    fn a_blank_line_between_frames_is_not_treated_as_a_tile() {
        let text = "\
1
Lattice=\"1 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"
Cu 0.0 0.0 0.0

1
Lattice=\"2 0 0 0 2 0 0 0 2\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"
H 1.0 0.0 0.0
";
        let serial = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(text.as_bytes(), 2).unwrap();
        assert_eq!(parallel.n_frames, 2);
        assert_eq!(parallel.positions, serial.positions);
        assert_eq!(expanded_species(&parallel), expanded_species(&serial));
    }

    #[test]
    fn threaded_tables_match_the_serial_scan() {
        let mut text = String::new();
        for frame in 0..6 {
            text.push_str("2\nLattice=\"4.0 0.0 0.0 0.0 4.0 0.0 0.0 0.0 4.0\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\n");
            text.push_str(&format!("Cu {frame}.125 0.25 0.5\nH 1.0 1.0 1.0\n"));
        }
        let serial = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(text.as_bytes(), 4).unwrap();
        assert_eq!(parallel.n_frames, serial.n_frames);
        assert_eq!(parallel.positions, serial.positions);
        assert_eq!(expanded_species(&parallel), expanded_species(&serial));
        assert_eq!(parallel.cell, serial.cell);
        let serial_symbols = expanded_species(&serial);
        let mut serial = serial;
        if let Some(column) = serial
            .columns
            .iter_mut()
            .find(|column| column.name == "species")
        {
            column.text = serial_symbols;
        }
        if let Some(column) = serial
            .columns
            .iter_mut()
            .find(|column| column.name == "pos")
        {
            column.real.clone_from(&serial.positions);
        }
        let serial_bytes = extxyz_bytes(
            serial.n_frames,
            serial.n_atoms,
            &serial.cell,
            &serial
                .columns
                .iter()
                .map(|column| column as &(dyn ExtxyzSource + Sync))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        // The parallel read moved species out of the column. Put it back
        // so the writer sees the same symbols as the serial table.
        let symbols = expanded_species(&parallel);
        let mut parallel = parallel;
        if let Some(column) = parallel
            .columns
            .iter_mut()
            .find(|column| column.name == "species")
        {
            column.text = symbols;
        }
        if let Some(column) = parallel
            .columns
            .iter_mut()
            .find(|column| column.name == "pos")
        {
            column.real.clone_from(&parallel.positions);
        }
        let parallel_bytes = extxyz_bytes_with_threads(
            parallel.n_frames,
            parallel.n_atoms,
            &parallel.cell,
            &parallel
                .columns
                .iter()
                .map(|column| column as &(dyn ExtxyzSource + Sync))
                .collect::<Vec<_>>(),
            4,
        )
        .unwrap();
        assert_eq!(parallel_bytes, serial_bytes);
    }

    const BOUNDARY_FRAME: &str = "Lattice=\"1 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3";

    fn assert_rejected_on_both_worker_counts(bytes: &[u8]) {
        for workers in [1, 2] {
            assert!(
                scan_extxyz_bytes(bytes, workers).is_err(),
                "workers={workers} accepted {:?}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    const HIDDEN_KEY_PLAIN: &[u8] = b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" comment=\"Properties=species:S:1:pos:R:3\" Properties=species:S:1:pos:R:3:forces:R:3\nH 0 0 0 0.1 0.2 0.3\n";
    const HIDDEN_KEY_ESCAPED: &[u8] = b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" comment=\"say \\\"Properties=species:S:1:pos:R:3\\\" more\" Properties=species:S:1:pos:R:3:forces:R:3\nH 0 0 0 0.1 0.2 0.3\n";

    fn assert_forces_survive(bytes: &[u8]) {
        for workers in [1, 2] {
            let tables = scan_extxyz_bytes(bytes, workers).unwrap();
            assert_eq!(tables.positions, vec![0.0, 0.0, 0.0], "workers={workers}");
            let forces = tables
                .columns
                .iter()
                .find(|column| column.name == "forces")
                .expect("forces column");
            assert_eq!(forces.real, vec![0.1, 0.2, 0.3], "workers={workers}");
        }
    }

    #[test]
    fn an_exponent_followed_by_a_second_dot_is_rejected() {
        // Reproducer A: `1e2` then `.3`.
        let species_pos = format!("1\n{BOUNDARY_FRAME}\nH 1e2.3 0 0\n");
        assert_rejected_on_both_worker_counts(species_pos.as_bytes());
        let with_forces = format!("1\n{BOUNDARY_FRAME}:forces:R:3\nH 1e2.3 0 0 0 0 0\n");
        assert_rejected_on_both_worker_counts(with_forces.as_bytes());
    }

    #[test]
    fn a_lattice_entry_with_trailing_text_is_rejected() {
        // Reproducer B: `1foo` is not a finished lattice entry.
        let text = b"1\nLattice=\"1 0 0 0 1 0 0 0 1foo\" Properties=species:S:1:pos:R:3\nH 0 0 0\n";
        assert_rejected_on_both_worker_counts(text);
        assert!(lattice_cell(b"1 0 0 0 1 0 0 0 1foo", 0).is_err());
        assert!(lattice_cell(b"1 0 0 0 1 0 0 0 1", 0).is_ok());
    }

    #[test]
    fn an_atom_count_with_trailing_text_is_rejected() {
        // Reproducer C: `2abc` is not a finished count.
        let text = format!("2abc\n{BOUNDARY_FRAME}\nH 0 0 0\nHe 1 0 0\n");
        assert_rejected_on_both_worker_counts(text.as_bytes());
        assert!(parse_f64(b"2abc").is_err());
        assert!(parse_f64(b"2").is_ok());
        assert!(parse_token_f64(b"1.5x").is_err());
        assert!(parse_token_f64(b"1.5e3").is_ok());
    }

    #[test]
    fn one_and_two_workers_agree_on_clean_and_unclean_numbers() {
        let unclean = [
            "H 1e2.3 0 0",
            "H 1e2e3 0 0",
            "H 1d0 0 0",
            "H 1.5-2 3",
            "H 1-2 3",
            "H 1.5+2 3",
            "H 1e2-3 0",
            "H 1e2x 0 0",
            "H 1.5x 0 0",
            "H 1x 0 0",
            "H 0 0",
        ];
        for line in unclean {
            let text = format!("1\n{BOUNDARY_FRAME}\n{line}\n");
            for workers in [1, 2] {
                let got = scan_extxyz_bytes(text.as_bytes(), workers);
                assert!(got.is_err(), "{workers} workers took {line}");
            }
        }
        for token in ["1e2", "1.5E-3", "-2", "+3", "-4.5E1", "0.1", "1e-320"] {
            let text = format!("1\n{BOUNDARY_FRAME}\nH {token} 0 0\n");
            let want = token.parse::<f64>().unwrap().to_bits();
            for workers in [1, 2] {
                let tables = scan_extxyz_bytes(text.as_bytes(), workers).unwrap();
                assert_eq!(tables.positions[0].to_bits(), want, "{workers} {token}");
            }
        }
    }

    /// The one-worker reader keeps a finished NaN or infinite coordinate and
    /// ignores a field after the last column. Two workers must do the same,
    /// on one frame, on several frames, and on one frame split by atoms.
    #[test]
    fn two_workers_keep_non_finite_coordinates_and_skip_extra_fields() {
        let lines = [
            "H nan 0 0",
            "H -inf 0 0",
            "H 1e999 0 0",
            "H 0 0 0 5",
            "H 0 0 0 xyz",
            "H 0 0 0 nan",
        ];
        // A uniform file keeps one symbol instead of an id per atom.
        let symbols = |tables: &XyzTables| -> Vec<String> {
            match &tables.uniform_species {
                Some(symbol) => vec![symbol.clone(); tables.positions.len() / 3],
                None => tables
                    .species_ids
                    .iter()
                    .map(|id| tables.species_pool[*id as usize].clone())
                    .collect(),
            }
        };
        for line in lines {
            let small = format!("2\n{BOUNDARY_FRAME}\n{line}\nH 1 2 3\n");
            let wide = format!(
                "4096\n{BOUNDARY_FRAME}\n{line}\n{}",
                "H 1 2 3\n".repeat(4095)
            );
            for text in [small.clone(), small.repeat(2), wide] {
                let one = scan_extxyz_bytes(text.as_bytes(), 1).unwrap();
                let two = scan_extxyz_bytes(text.as_bytes(), 2).unwrap();
                let bits = |values: &[f64]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
                assert_eq!(bits(&one.positions), bits(&two.positions), "{line}");
                assert_eq!(symbols(&one), symbols(&two), "{line}");
            }
        }
    }

    const ULP_FRAME: &str = "Lattice=\"1 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3";

    /// A fixed-seed generator, so a failure repeats.
    fn next_random(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *state >> 33
    }

    /// A decimal with 15 to 14 + spread digits, an optional minus sign, and
    /// one to three digits before the point. A file with a token of 18 or
    /// more digits leaves the fast scanner, so scans use a spread of 3.
    fn random_decimal(state: &mut u64, spread: u64) -> String {
        let digits = 15 + (next_random(state) % spread) as usize;
        let int_digits = 1 + (next_random(state) % 3) as usize;
        let mut text = String::new();
        if next_random(state).is_multiple_of(2) {
            text.push('-');
        }
        for index in 0..digits {
            if index == int_digits {
                text.push('.');
            }
            let digit = if index == 0 {
                1 + next_random(state) % 9
            } else {
                next_random(state) % 10
            };
            text.push(char::from(b'0' + digit as u8));
        }
        text
    }

    fn assert_positions_are_the_bits_of_str_parse(text: &str, tokens: &[String]) {
        for workers in [2, 1] {
            let tables = scan_extxyz_bytes(text.as_bytes(), workers).unwrap();
            assert_eq!(tables.positions.len(), tokens.len(), "workers={workers}");
            for (value, token) in tables.positions.iter().zip(tokens) {
                let expected: f64 = token.parse().unwrap();
                assert_eq!(
                    value.to_bits(),
                    expected.to_bits(),
                    "workers={workers} token={token}"
                );
            }
        }
    }

    #[test]
    fn long_decimals_from_the_audit_store_the_bits_of_str_parse() {
        let tokens: Vec<String> = [
            "9.354977936954821",
            "0.5",
            "-2",
            "-9.969400671117887",
            "1",
            "0",
        ]
        .iter()
        .map(|token| token.to_string())
        .collect();
        let text = format!(
            "2\n{ULP_FRAME}\nH {} {} {}\nHe {} {} {}\n",
            tokens[0], tokens[1], tokens[2], tokens[3], tokens[4], tokens[5]
        );
        assert_positions_are_the_bits_of_str_parse(&text, &tokens);
    }

    #[test]
    fn next_number_matches_str_parse_on_random_long_decimals() {
        let mut state = 0x5eed_u64;
        for _ in 0..4000 {
            let token = random_decimal(&mut state, 5);
            let expected: f64 = token.parse().unwrap();
            let mut index = 0;
            let value = next_number(token.as_bytes(), &mut index).expect(&token);
            assert_eq!(value.to_bits(), expected.to_bits(), "token={token}");
            assert_eq!(index, token.len(), "token={token}");
        }
    }

    #[test]
    fn random_long_decimals_read_the_same_on_one_and_two_workers() {
        let mut state = 0xdec1_u64;
        for spread in [3, 5] {
            let tokens: Vec<String> = (0..4500)
                .map(|_| random_decimal(&mut state, spread))
                .collect();
            let mut text = format!("1500\n{ULP_FRAME}\n");
            for atom in tokens.chunks(3) {
                text.push_str(&format!("C {} {} {}\n", atom[0], atom[1], atom[2]));
            }
            assert_positions_are_the_bits_of_str_parse(&text, &tokens);
        }
    }

    #[test]
    fn a_file_over_one_mebibyte_of_long_decimals_matches_str_parse() {
        let mut state = 0xb16_u64;
        let mut tokens = Vec::new();
        let mut text = String::new();
        while text.len() < (1 << 20) + (1 << 16) {
            let frame: Vec<String> = (0..3).map(|_| random_decimal(&mut state, 3)).collect();
            text.push_str(&format!(
                "1\n{ULP_FRAME}\nN {} {} {}\n",
                frame[0], frame[1], frame[2]
            ));
            tokens.extend(frame);
        }
        assert_positions_are_the_bits_of_str_parse(&text, &tokens);
        #[cfg(feature = "parallel")]
        {
            let tables = scan_extxyz_bytes(text.as_bytes(), 4).unwrap();
            for (value, token) in tables.positions.iter().zip(&tokens) {
                let expected: f64 = token.parse().unwrap();
                assert_eq!(
                    value.to_bits(),
                    expected.to_bits(),
                    "workers=4 token={token}"
                );
            }
        }
    }

    /// `shortest` to `shortest + spread - 1` digits with the point anywhere after
    /// the first digit. A token with no point gets an exponent about half
    /// the time.
    fn random_token(state: &mut u64, shortest: usize, spread: u64) -> String {
        let digits = shortest + (next_random(state) % spread) as usize;
        let point = 1 + (next_random(state) % digits as u64) as usize;
        let mut text = String::new();
        if next_random(state).is_multiple_of(2) {
            text.push('-');
        }
        for index in 0..digits {
            if index == point {
                text.push('.');
            }
            text.push(char::from(b'0' + (next_random(state) % 10) as u8));
        }
        // The fast scanner reads an exponent only straight after the integer
        // digits. After a fraction it leaves the token to the general scanner.
        if point == digits && next_random(state).is_multiple_of(2) {
            let exponent = next_random(state) as i64 % 61 - 30;
            text.push_str(&format!("e{exponent}"));
        }
        text
    }

    fn assert_next_number_is_the_bits_of_str_parse(token: &str) {
        let expected: f64 = token.parse().unwrap();
        // Another number follows on the line, as in an atom row.
        let line = format!("{token} 1.5");
        let mut index = 0;
        let value = next_number(line.as_bytes(), &mut index).expect(token);
        assert_eq!(value.to_bits(), expected.to_bits(), "token={token}");
        assert_eq!(index, token.len(), "token={token}");
    }

    #[test]
    fn a_hundred_thousand_seeded_tokens_match_str_parse() {
        let mut state = 0x1ee7_u64;
        for _ in 0..100_000 {
            assert_next_number_is_the_bits_of_str_parse(&random_token(&mut state, 15, 5));
        }
    }

    #[test]
    fn a_hundred_thousand_seeded_tokens_of_any_length_match_str_parse() {
        let mut state = 0xa11_u64;
        for _ in 0..100_000 {
            assert_next_number_is_the_bits_of_str_parse(&random_token(&mut state, 1, 19));
        }
    }

    #[test]
    fn exact_halfway_decimals_round_to_even_like_str_parse() {
        // Above 2^52 the spacing is 1, so k.5 is a tie. Between 2^51 and
        // 2^52 the spacing is 0.5, so k.25 and k.75 are ties.
        let mut state = 0xca75_u64;
        for _ in 0..5_000 {
            let high = (1u64 << 52) + next_random(&mut state) % ((1u64 << 53) - (1u64 << 52));
            assert_next_number_is_the_bits_of_str_parse(&format!("{high}.5"));
            assert_next_number_is_the_bits_of_str_parse(&format!("-{high}.5"));
            let low = (1u64 << 51) + next_random(&mut state) % (1u64 << 51);
            assert_next_number_is_the_bits_of_str_parse(&format!("{low}.25"));
            assert_next_number_is_the_bits_of_str_parse(&format!("{low}.75"));
        }
    }

    #[test]
    fn eisel_lemire_edge_decimals_match_str_parse() {
        for token in [
            "9007199254740992.0",
            "9007199254740993.0",
            "9007199254740994.0",
            "9007199254740995.0",
            "900719925474099.3",
            "900719925474099.25",
            "9007199254740992.5",
            "9007199254740993.5",
            "4503599627370496.5",
            "4503599627370497.5",
            "2251799813685248.25",
            "2251799813685248.75",
            "1125899906842624.125",
            "0.9007199254740993",
            "0.09007199254740993",
            "0.90071992547409925",
            "90071992547409.93",
            "9007199254740993",
            "18014398509481985",
            "36028797018963969",
            "123456789012345678",
            "0.123456789012345678",
            "999999999999999999",
            "99999999999999999.9",
            "0.99999999999999999",
            "1.00000000000000011102230246251565",
            "1.0000000000000002220446049250313",
            "1.00000000000000011",
            "1.00000000000000022",
            "4.35",
            "0.1000000000000000055511151231257827",
        ] {
            assert_next_number_is_the_bits_of_str_parse(token);
            assert_next_number_is_the_bits_of_str_parse(&format!("-{token}"));
        }
    }

    #[test]
    fn short_decimals_still_match_str_parse() {
        for token in [
            "0.1",
            "123.456",
            "-0.0",
            "9007199254740992.0",
            "0.000000000000001",
        ] {
            let expected: f64 = token.parse().unwrap();
            let mut index = 0;
            let value = next_number(token.as_bytes(), &mut index).unwrap();
            assert_eq!(value.to_bits(), expected.to_bits(), "token={token}");
        }
    }

    #[test]
    fn long_decimals_that_stop_inside_a_token_are_refused() {
        let prefixes = [
            "0.1234567890123456",
            "-0.12345678901234567",
            "123.45678901234567",
            "9007199254740993.5",
            "1234567890123456789",
            "0.12345678901234567890123",
            "1.2345678901234567e5",
        ];
        for prefix in prefixes {
            for tail in ["x", "-2", "+2", "..3", "e", "e+", "abc"] {
                let token = format!("{prefix}{tail}");
                let mut index = 0;
                assert!(
                    next_number(token.as_bytes(), &mut index).is_none(),
                    "token={token}"
                );
                let text = format!("1\n{ULP_FRAME}\nH {token} 0 0\n");
                assert!(
                    scan_extxyz_bytes(text.as_bytes(), 1).is_err(),
                    "1 worker accepted {token}"
                );
                assert!(
                    scan_extxyz_bytes(text.as_bytes(), 2).is_err(),
                    "2 workers accepted {token}"
                );
            }
            let expected: f64 = prefix.parse().unwrap();
            let text = format!("1\n{ULP_FRAME}\nH {prefix} 0 0\n");
            for workers in [1, 2] {
                let tables = scan_extxyz_bytes(text.as_bytes(), workers).unwrap();
                assert_eq!(
                    tables.positions[0].to_bits(),
                    expected.to_bits(),
                    "prefix={prefix} workers={workers}"
                );
            }
        }
    }

    #[test]
    fn a_quoted_properties_value_does_not_hide_the_real_key() {
        assert_forces_survive(HIDDEN_KEY_PLAIN);
    }

    #[test]
    fn an_escaped_quote_does_not_end_a_quoted_value_early() {
        assert_forces_survive(HIDDEN_KEY_ESCAPED);
    }

    #[test]
    fn a_key_glued_to_a_closing_quote_is_read_end_to_end() {
        let glued_lattice = b"1\nLattice=\"1 0 0 0 1 0 0 0 1\"Properties=species:S:1:pos:R:3:forces:R:3\nH 0 0 0 0.1 0.2 0.3\n";
        let hidden_then_glued = b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" comment=\"Properties=species:S:1:pos:R:3\"Properties=species:S:1:pos:R:3:forces:R:3\nH 0 0 0 0.1 0.2 0.3\n";
        assert_forces_survive(glued_lattice);
        assert_forces_survive(hidden_then_glued);
    }

    /// A frame whose comment line is `comment_line` and whose one atom row
    /// carries the three forces.
    fn frame_with_comment(comment_line: &str) -> Vec<u8> {
        format!("1\n{comment_line}\nH 0 0 0 0.1 0.2 0.3\n").into_bytes()
    }

    const UNCLOSED_LATTICE: &str = "Lattice=\"1 0 0 0 1 0 0 0 1\"";
    const UNCLOSED_FULL: &str = "Properties=species:S:1:pos:R:3:forces:R:3";
    const UNCLOSED_SHORT: &str = "Properties=species:S:1:pos:R:3";

    #[test]
    fn a_key_glued_to_an_unclosed_quote_is_read() {
        assert_forces_survive(&frame_with_comment(&format!(
            "{UNCLOSED_LATTICE} comment=\"{UNCLOSED_FULL}"
        )));
    }

    #[test]
    fn a_key_in_the_middle_of_a_word_after_an_unclosed_quote_is_read() {
        assert_forces_survive(&frame_with_comment(&format!(
            "{UNCLOSED_LATTICE} comment=\"xxProperties=species:S:1:pos:R:3:forces:R:3"
        )));
    }

    #[test]
    fn an_escaped_closer_at_the_end_of_the_lattice_leaves_the_key_readable() {
        // The lattice entry `1\` is unfinished, so the frame is refused, but
        // the key after the escaped closer must still be found.
        let comment = format!("Lattice=\"1 0 0 0 1 0 0 0 1\\\"{UNCLOSED_FULL}");
        assert_eq!(
            quoted_after(comment.as_bytes(), b"Properties="),
            Some(&b"species:S:1:pos:R:3:forces:R:3"[..])
        );
        let text = frame_with_comment(&comment);
        for workers in [1, 2] {
            assert!(
                scan_extxyz_bytes(&text, workers).is_err(),
                "workers={workers}"
            );
        }
    }

    #[test]
    fn the_first_key_wins_after_an_unclosed_quote_as_it_did_before() {
        // Full key first: the forces survive on both worker counts.
        assert_forces_survive(&frame_with_comment(&format!(
            "{UNCLOSED_LATTICE} comment=\"{UNCLOSED_FULL} {UNCLOSED_SHORT}"
        )));
        // Short key first, atom row without forces: both counts read it
        // and agree.
        let text = format!(
            "1\n{UNCLOSED_LATTICE} comment=\"x\\\"{UNCLOSED_SHORT} {UNCLOSED_FULL}\nH 0 0 0\n"
        );
        let one = scan_extxyz_bytes(text.as_bytes(), 1).unwrap();
        let two = scan_extxyz_bytes(text.as_bytes(), 2).unwrap();
        assert_eq!(one.positions, vec![0.0, 0.0, 0.0]);
        assert_eq!(one.positions, two.positions);
        assert_eq!(one.columns.len(), two.columns.len());
    }

    #[test]
    fn an_unclosed_quote_keeps_the_key_search_of_the_plain_substring() {
        assert_eq!(
            quoted_after(b"c=\"Properties=1", b"Properties="),
            Some(&b"1"[..])
        );
        assert_eq!(
            quoted_after(b"c=\"xxProperties=1 Properties=2", b"Properties="),
            Some(&b"1"[..])
        );
        assert_eq!(
            quoted_after(b"Lattice=\"1 0 0\\\"Properties=1", b"Properties="),
            Some(&b"1"[..])
        );
        assert_eq!(quoted_after(b"c=\"Prop", b"Properties="), None);
    }

    #[test]
    fn a_key_counts_only_at_the_start_of_a_token_outside_quotes() {
        assert_eq!(
            quoted_after(b"c=\"Lattice=1\" Lattice=\"2 0\"", b"Lattice="),
            Some(&b"2 0"[..])
        );
        assert_eq!(
            quoted_after(b"c=\"a \\\"b\\\" Lattice=1\" Lattice=3", b"Lattice="),
            Some(&b"3"[..])
        );
        assert_eq!(
            quoted_after(b"XLattice=1 Lattice=2", b"Lattice="),
            Some(&b"2"[..])
        );
        assert_eq!(
            quoted_after(b"Lattice=\"a \\\" b\" t", b"Lattice="),
            Some(&b"a \\\" b"[..])
        );
        assert_eq!(quoted_after(b"c=\"Lattice=1\"", b"Lattice="), None);
        // A key glued to a closing quote still counts, as it did before.
        assert_eq!(
            quoted_after(b"a=\"x\"Properties=1 b=2", b"Properties="),
            Some(&b"1"[..])
        );
        assert_eq!(
            quoted_after(b"c=\"Properties=0\"Properties=1", b"Properties="),
            Some(&b"1"[..])
        );
        // An unclosed quote is still searched, as it was before.
        assert_eq!(
            quoted_after(b"c=\"x Lattice=1", b"Lattice="),
            Some(&b"1"[..])
        );
        assert_eq!(
            quoted_after(b"c=\"x \\\" Lattice=1", b"Lattice="),
            Some(&b"1"[..])
        );
    }

    #[test]
    fn a_quoted_value_and_a_bare_value_both_return_the_bytes() {
        assert_eq!(quoted_after(b"Lattice=10 0", b"Lattice="), Some(&b"10"[..]));
        assert_eq!(
            quoted_after(b"Lattice=\"10 0\" tail", b"Lattice="),
            Some(&b"10 0"[..])
        );
        assert_eq!(quoted_after(b"no key", b"Lattice="), None);
        assert!(property_columns(b"pos").is_err());
        let columns = property_columns(b"species:S:1:pos:R:3:masses:R:1").unwrap();
        assert_eq!(columns[0].name, "species");
        assert_eq!(columns[1].offset, 1);
        assert_eq!(columns[2].offset, 4);
    }

    #[test]
    fn one_frame_keeps_lattice_position_and_mass() {
        let text = "\
2
Lattice=\"10 0 0 0 12 0 0 0 14\" Properties=species:S:1:pos:R:3:masses:R:1 pbc=\"T T T\"
Cu 1.0 2.0 3.0 63.546
Cu 4.0 5.0 6.0 63.546
";
        let tables = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        assert_eq!(tables.n_frames, 1);
        assert_eq!(tables.n_atoms, 2);
        assert_eq!(tables.positions, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(tables.masses, vec![63.546, 63.546]);
        assert_eq!(
            expanded_species(&tables),
            vec!["Cu".to_string(), "Cu".to_string()]
        );
        assert!(tables.columns.iter().any(|column| column.name == "species"));
        assert!((tables.cell[0] - 10.0).abs() < 1e-12);
        assert!((tables.cell[3] - 90.0).abs() < 1e-8);
    }

    #[test]
    fn forces_and_species_round_trip_from_the_small_fixture() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("bench/h2h/fixtures/small-1.extxyz");
        let tables = tables_from_extxyz_path(&path).unwrap();
        assert_eq!(tables.n_frames, 1);
        assert_eq!(tables.n_atoms, 10);
        assert!(
            expanded_species(&tables)
                .iter()
                .all(|symbol| symbol == "Cu")
        );
        let forces = tables
            .columns
            .iter()
            .find(|column| column.name == "forces")
            .unwrap();
        assert_eq!(forces.width, 3);
        assert!((forces.real[3] - 0.25).abs() < 1e-12);
        assert!((forces.real[4] - 0.5).abs() < 1e-12);
        assert!((forces.real[5] - 1.0).abs() < 1e-12);
        let names: Vec<_> = tables
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        assert_eq!(names, vec!["species", "pos", "masses", "forces"]);
    }

    #[test]
    fn written_bytes_reread_with_the_same_species_and_forces() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("bench/h2h/fixtures/small-n.extxyz");
        let tables = tables_from_extxyz_path(&path).unwrap();
        let bytes = tables_to_extxyz_bytes(&tables).unwrap();
        let again = tables_from_extxyz_bytes(&bytes).unwrap();
        assert_eq!(expanded_species(&again), expanded_species(&tables));
        assert_eq!(again.positions, tables.positions);
        assert_eq!(again.masses, tables.masses);
        let forces = |item: &XyzTables| {
            item.columns
                .iter()
                .find(|column| column.name == "forces")
                .unwrap()
                .real
                .clone()
        };
        assert_eq!(forces(&again), forces(&tables));
        assert!((again.cell[3] - 90.0).abs() < 1e-8);
    }

    #[test]
    fn frames_cover_quotes_angles_blank_lines_and_errors() {
        let _scratch = tempfile::tempdir().unwrap();
        assert_eq!(
            tables_from_extxyz_bytes(
                b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" Properties=pos:R:3\nCu nope 0 0\n"
            )
            .unwrap_err(),
            "float"
        );
        let text = "\r\n2\r\nLattice=\"10 0 0 0 12 0 0 0 14\" Properties=species:S:1:pos:R:3:masses:R:1\r\nCu 1 2 3 63.546\r\nCu 4 5 6 63.546\r\n";
        let tables = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        assert_eq!(tables.n_frames, 1);
        assert_eq!(tables.n_atoms, 2);
        assert_eq!(tables.positions.len(), 6);
        assert_eq!(tables.masses[0], 63.546);
        assert!((tables.cell[0] - 10.0).abs() < 1e-9);

        let no_newline =
            b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3\nH 0 1 2";
        let one = tables_from_extxyz_bytes(no_newline).unwrap();
        assert_eq!(one.positions, vec![0.0, 1.0, 2.0]);
        assert!(one.masses[0].is_nan());

        assert_eq!(tables_from_extxyz_bytes(b"\n\n").unwrap_err(), "no frames");
        assert_eq!(tables_from_extxyz_bytes(b"1\n").unwrap_err(), "comment");
        assert_eq!(
            tables_from_extxyz_bytes(
                b"2\nLattice=\"1 0 0 0 1 0 0 0 1\" Properties=pos:R:3\nH 0 0 0\n"
            )
            .unwrap_err(),
            "atoms"
        );
        assert_eq!(
            tables_from_extxyz_bytes(b"1\nnote\nH 0 0 0\n").unwrap_err(),
            "lattice"
        );
        assert_eq!(
            tables_from_extxyz_bytes(b"1\nLattice=\"1 0 0 0 1 0 0 0 1\"\nH 0 0 0\n").unwrap_err(),
            "properties"
        );
        assert_eq!(
            tables_from_extxyz_bytes(
                b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" Properties=masses:R:1\nH 1\n"
            )
            .unwrap_err(),
            "pos"
        );
        assert_eq!(
            tables_from_extxyz_bytes(b"1\nLattice=\"1 0 0\" Properties=pos:R:3\nH 0 0 0\n")
                .unwrap_err(),
            "lattice"
        );
        assert_eq!(
            tables_from_extxyz_bytes(b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" Properties=pos\nH 0 0 0\n")
                .unwrap_err(),
            "properties"
        );
        assert_eq!(
            tables_from_extxyz_bytes(
                b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" Properties=pos:R:x\nH 0 0 0\n"
            )
            .unwrap_err(),
            "float"
        );
        assert_eq!(
            tables_from_extxyz_bytes(
                b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" Properties=pos:R:3\nH 0 nope 2\n"
            )
            .unwrap_err(),
            "float"
        );
        assert_eq!(
            tables_from_extxyz_bytes(
                b"1\nLattice=\"nope 0 0 0 1 0 0 0 1\" Properties=pos:R:3\nH 0 0 0\n"
            )
            .unwrap_err(),
            "lattice"
        );
        assert_eq!(tables_from_extxyz_bytes(b"abc\n").unwrap_err(), "float");
        assert_eq!(
            tables_from_extxyz_bytes(b"1\nLattice=\"1 0 0 Properties=pos:R:3\nH 0 0 0\n")
                .unwrap_err(),
            "lattice"
        );
        assert_eq!(
            tables_from_extxyz_bytes(b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" Properties=\nH 0 0 0\n")
                .unwrap_err(),
            "pos"
        );
        assert_eq!(
            tables_from_extxyz_bytes(
                b"1\nLattice=\"1 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3\n\n"
            )
            .unwrap_err(),
            "atom"
        );

        let missing = tables_from_extxyz_path(std::path::Path::new("/no/such/extxyz")).unwrap_err();
        assert_eq!(missing, "read");
        let path = _scratch
            .path()
            .join(format!("readcon-extxyz-{}.xyz", std::process::id()));
        std::fs::write(&path, no_newline).unwrap();
        let from_path = tables_from_extxyz_path(&path).unwrap();
        assert_eq!(from_path.n_frames, 1);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn per_thread_buffers_match_the_serial_formatter() {
        fn written(text: &str, workers: usize) -> Vec<u8> {
            let tables = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
            let symbols = expanded_species(&tables);
            let mut columns = tables.columns.clone();
            if let Some(column) = columns.iter_mut().find(|column| column.name == "species") {
                column.text.clone_from(&symbols);
            }
            if let Some(column) = columns.iter_mut().find(|column| column.name == "pos") {
                column.real.clone_from(&tables.positions);
            }
            let sources: Vec<&(dyn ExtxyzSource + Sync)> = columns
                .iter()
                .map(|column| column as &(dyn ExtxyzSource + Sync))
                .collect();
            extxyz_bytes_with_threads(
                tables.n_frames,
                tables.n_atoms,
                &tables.cell,
                &sources,
                workers,
            )
            .unwrap()
        }
        let mut wide = String::from(
            "4096\nLattice=\"4 0 0 0 5 0 0 0 6\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\n",
        );
        for index in 0..4096 {
            wide.push_str(&format!("Cu {} 0.25 0.5\n", index as f64 * 0.125));
        }
        let serial = written(&wide, 1);
        assert_eq!(written(&wide, 8), serial);
        let mut many = String::new();
        for frame in 0..32 {
            many.push_str(&format!(
                "2\nLattice=\"{frame}.5 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\nCu 0.1 0.2 0.3\nH 1 0 0\n"
            ));
        }
        let serial = written(&many, 1);
        assert_eq!(written(&many, 2), serial);
        assert_eq!(written(&many, 8), serial);
    }

    fn assert_same_tables(left: &XyzTables, right: &XyzTables) {
        assert_eq!(left.n_frames, right.n_frames);
        assert_eq!(left.n_atoms, right.n_atoms);
        assert_eq!(left.uniform_species, right.uniform_species);
        assert_eq!(expanded_species(left), expanded_species(right));
        for (a, b) in left.positions.iter().zip(&right.positions) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        for (a, b) in left.masses.iter().zip(&right.masses) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        for (a, b) in left.cell.iter().zip(&right.cell) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        assert_eq!(left.columns.len(), right.columns.len());
        for (a, b) in left.columns.iter().zip(&right.columns) {
            assert_eq!(a.name, b.name);
            assert_eq!(a.text, b.text);
            for (x, y) in a.real.iter().zip(&b.real) {
                assert_eq!(x.to_bits(), y.to_bits());
            }
        }
    }

    /// Extra columns keep this off the species/pos fast path. Eight workers
    /// must still match the serial scan.
    #[test]
    fn a_wide_general_frame_matches_the_serial_scan() {
        let n = 4096usize;
        let mut text = format!(
            "{n}\nLattice=\"4 0 0 0 5 0 0 0 6\" Properties=species:S:1:pos:R:3:vel:R:3 pbc=\"T T T\"\n"
        );
        for index in 0..n {
            text.push_str(&format!("Cu {index}.125 0.25 0.5 0.1 0.2 0.3\n"));
        }
        let serial = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(text.as_bytes(), 8).unwrap();
        assert_same_tables(&serial, &parallel);
    }

    #[test]
    fn a_split_frame_does_not_become_uniform_when_workers_disagree() {
        let n = 65536usize;
        let mut text = format!(
            "{n}\nLattice=\"4 0 0 0 5 0 0 0 6\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\n"
        );
        for index in 0..n {
            let symbol = if index < n / 2 { "Cu" } else { "H" };
            text.push_str(&format!("{symbol} {index}.125 0.25 0.5\n"));
        }
        assert!(text.len() >= (1 << 20));
        let serial = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(text.as_bytes(), 8).unwrap();
        assert!(serial.uniform_species.is_none());
        assert!(parallel.uniform_species.is_none());
        assert_same_tables(&serial, &parallel);
        let names = expanded_species(&parallel);
        assert_eq!(names[0], "Cu");
        assert_eq!(names[n / 2 - 1], "Cu");
        assert_eq!(names[n / 2], "H");
        assert_eq!(names[n - 1], "H");
    }

    #[test]
    fn a_changing_lattice_stays_per_frame_when_the_file_is_indexed() {
        let frames = 320usize;
        let atoms = 200usize;
        let symbols = ["Cu", "Ni", "Al", "H"];
        let mut text = String::new();
        for frame in 0..frames {
            text.push_str(&format!(
                "{atoms}\nLattice=\"{frame}.5 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\n"
            ));
            for atom in 0..atoms {
                let symbol = symbols[atom % 4];
                text.push_str(&format!("{symbol} {frame}.{atom} 0.25 0.5\n"));
            }
        }
        assert!(text.len() >= (1 << 20));
        let serial = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(text.as_bytes(), 8).unwrap();
        assert!(serial.uniform_species.is_none());
        assert_same_tables(&serial, &parallel);
        assert_eq!(serial.cell[0].to_bits(), 0.5f64.to_bits());
        assert_eq!(
            serial.cell[6 * (frames - 1)].to_bits(),
            ((frames - 1) as f64 + 0.5).to_bits()
        );
    }

    #[test]
    fn uniform_worker_slices_of_different_symbols_stay_mixed() {
        let mut text = String::new();
        for frame in 0..4 {
            let symbol = if frame < 2 { "Cu" } else { "H" };
            let lattice = frame as f64 + 0.5;
            text.push_str(&format!(
                "2\nLattice=\"{lattice} 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\n{symbol} 0.1 0.2 0.3\n{symbol} 1 0 0\n"
            ));
        }
        let serial = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(text.as_bytes(), 2).unwrap();
        assert!(parallel.uniform_species.is_none());
        assert_eq!(
            expanded_species(&parallel),
            ["Cu", "Cu", "Cu", "Cu", "H", "H", "H", "H"].map(str::to_string)
        );
        assert_same_tables(&serial, &parallel);
    }

    #[test]
    fn a_later_frame_with_a_different_properties_line_is_rejected() {
        let text = "\
2
Lattice=\"1 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"
Cu 0 0 0
H 1 0 0
2
Lattice=\"2 0 0 0 2 0 0 0 2\" Properties=species:S:1:pos:R:3:masses:R:1 pbc=\"T T T\"
Cu 0 0 0 63.546
H 1 0 0 1.008
";
        let serial = tables_from_extxyz_bytes(text.as_bytes()).unwrap_err();
        let parallel = scan_extxyz_bytes(text.as_bytes(), 8).unwrap_err();
        assert_eq!(parallel, "properties");
        assert_eq!(serial, "properties");
    }

    #[test]
    fn extra_text_and_real_columns_match_the_serial_scan() {
        let text = "\
2
Lattice=\"1 0 0 0 2 0 0 0 3\" Properties=species:S:1:pos:R:3:label:S:1:forces:R:3 pbc=\"T T T\"
Cu 0.1 0.2 0.3 alpha 0.25 0.5 1.0
H 1 0 0 beta 0 0 0
2
Lattice=\"4 0 0 0 5 0 0 0 6\" Properties=species:S:1:pos:R:3:label:S:1:forces:R:3 pbc=\"T T T\"
Ni 0 0 1 gamma -1.5 0 0
Al 2 0 0 delta 0.125 0.25 0.5
";
        let serial = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(text.as_bytes(), 4).unwrap();
        assert_same_tables(&serial, &parallel);
        let label = parallel
            .columns
            .iter()
            .find(|column| column.name == "label")
            .unwrap();
        assert_eq!(
            label.text,
            ["alpha", "beta", "gamma", "delta"].map(str::to_string)
        );
    }

    #[test]
    fn path_writes_match_the_serial_bytes_for_mixed_frames_and_a_wide_frame() {
        let scratch = tempfile::tempdir().unwrap();
        fn write_both(dir: &std::path::Path, text: &str, workers: usize) -> (Vec<u8>, Vec<u8>) {
            let tables = tables_from_extxyz_bytes(text.as_bytes()).unwrap();
            let symbols = expanded_species(&tables);
            let mut columns = tables.columns.clone();
            if let Some(column) = columns.iter_mut().find(|column| column.name == "species") {
                column.text.clone_from(&symbols);
            }
            if let Some(column) = columns.iter_mut().find(|column| column.name == "pos") {
                column.real.clone_from(&tables.positions);
            }
            let sources: Vec<&(dyn ExtxyzSource + Sync)> = columns
                .iter()
                .map(|column| column as &(dyn ExtxyzSource + Sync))
                .collect();
            let memory = extxyz_bytes_with_threads(
                tables.n_frames,
                tables.n_atoms,
                &tables.cell,
                &sources,
                1,
            )
            .unwrap();
            let path = dir.join(format!(
                "readcon-extxyz-path-{}-{workers}-{}.xyz",
                std::process::id(),
                tables.n_frames
            ));
            extxyz_path_with_threads(
                &path,
                tables.n_frames,
                tables.n_atoms,
                &tables.cell,
                &sources,
                workers,
            )
            .unwrap();
            let got = std::fs::read(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            (memory, got)
        }
        let mut many = String::new();
        for frame in 0..32 {
            many.push_str(&format!(
                "2\nLattice=\"{frame}.5 0 0 0 1 0 0 0 1\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\nCu 0.1 0.2 0.3\nH 1 0 0\n"
            ));
        }
        let (memory, got) = write_both(scratch.path(), &many, 8);
        assert_eq!(got, memory);
        let mut wide = String::from(
            "4096\nLattice=\"4 0 0 0 5 0 0 0 6\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\n",
        );
        for index in 0..4096 {
            let symbol = if index < 2048 { "Cu" } else { "Ni" };
            wide.push_str(&format!("{symbol} {index}.125 0.25 0.5\n"));
        }
        let (memory, got) = write_both(scratch.path(), &wide, 8);
        assert_eq!(got, memory);
    }

    fn species_ids(tables: &XyzTables) -> Vec<u32> {
        let n = tables.n_frames.saturating_mul(tables.n_atoms);
        if tables.uniform_species.is_some() || tables.species_ids.is_empty() {
            return vec![0; n];
        }
        tables.species_ids.clone()
    }

    #[test]
    fn repeated_non_utf8_symbols_share_one_id_on_every_scan() {
        let n = 4096usize;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(format!("{n}\n").as_bytes());
        bytes.extend_from_slice(
            b"Lattice=\"4 0 0 0 5 0 0 0 6\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\n",
        );
        let mut line = b"\xff 0.125 0.25 0.5".to_vec();
        while line.len() < 260 {
            line.push(b' ');
        }
        line.push(b'\n');
        for _ in 0..n {
            bytes.extend_from_slice(&line);
        }
        assert!(bytes.len() >= (1 << 20), "file is {} bytes", bytes.len());
        let serial = tables_from_extxyz_bytes(&bytes).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(&bytes, 4).unwrap();
        assert_eq!(expanded_species(&serial), expanded_species(&parallel));
        let serial_ids = species_ids(&serial);
        let parallel_ids = species_ids(&parallel);
        assert_eq!(parallel_ids, serial_ids);
        assert!(
            serial_ids.iter().all(|id| *id == 0),
            "serial ids {:?} pool {}",
            &serial_ids[..8.min(serial_ids.len())],
            serial.species_pool.len()
        );
        assert!(
            serial.uniform_species.is_some() || serial.species_pool.len() == 1,
            "pool {}",
            serial.species_pool.len()
        );
    }

    fn wide_bytes(properties: &str, rows: &[&str]) -> Vec<u8> {
        let mut comment =
            format!("Lattice=\"1 0 0 0 1 0 0 0 1\" Properties={properties} pbc=\"T T T\"");
        let pad = (1usize << 20).saturating_sub(comment.len());
        comment.push_str(&" ".repeat(pad));
        let mut bytes = Vec::with_capacity((1 << 20) + 256);
        for _ in 0..2 {
            bytes.extend_from_slice(format!("{}\n", rows.len()).as_bytes());
            bytes.extend_from_slice(comment.as_bytes());
            bytes.push(b'\n');
            for row in rows {
                bytes.extend_from_slice(row.as_bytes());
                bytes.push(b'\n');
            }
        }
        assert!(bytes.len() >= (1 << 20));
        bytes
    }

    #[test]
    fn a_wide_mass_column_matches_the_serial_scan() {
        let bytes = wide_bytes(
            "species:S:1:pos:R:3:masses:R:2:charge:R:1",
            &["Cu 0.25 0.5 0.75 1.5 2.5 -1.0", "H 1.0 0.0 0.0 3.5 4.5 0.5"],
        );
        let serial = tables_from_extxyz_bytes(&bytes).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(&bytes, 2).unwrap();
        assert_eq!(parallel.n_frames, serial.n_frames);
        assert_eq!(parallel.n_atoms, serial.n_atoms);
        assert_eq!(expanded_species(&parallel), expanded_species(&serial));
        let bits = |values: &[f64]| {
            values
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        };
        assert_eq!(bits(&parallel.positions), bits(&serial.positions));
        assert_eq!(bits(&parallel.masses), bits(&serial.masses));
        assert_eq!(bits(&parallel.cell), bits(&serial.cell));
        for (left, right) in serial.columns.iter().zip(&parallel.columns) {
            assert_eq!(left.name, right.name);
            if left.name == "pos" {
                continue;
            }
            assert_eq!(left.text, right.text);
            assert_eq!(bits(&left.real), bits(&right.real), "{}", left.name);
        }
        let mass = serial
            .columns
            .iter()
            .find(|column| column.name == "masses")
            .expect("masses");
        assert_eq!(mass.real.len(), serial.n_frames * serial.n_atoms * 2);
        assert_eq!(
            mass.real.len(),
            parallel
                .columns
                .iter()
                .find(|column| column.name == "masses")
                .expect("masses")
                .real
                .len()
        );
    }

    #[test]
    fn a_wide_second_position_column_matches_the_serial_scan() {
        let bytes = wide_bytes(
            "species:S:1:pos:R:3:pos:R:3",
            &["Cu 0.25 0.5 0.75 1.5 2.5 3.5", "H 1.0 0.0 0.0 4.0 5.0 6.0"],
        );
        let serial = tables_from_extxyz_bytes(&bytes).unwrap();
        let parallel = tables_from_extxyz_bytes_with_threads(&bytes, 2).unwrap();
        assert_same_tables(&serial, &parallel);
        let serial_pos: Vec<_> = serial
            .columns
            .iter()
            .filter(|column| column.name == "pos")
            .collect();
        let parallel_pos: Vec<_> = parallel
            .columns
            .iter()
            .filter(|column| column.name == "pos")
            .collect();
        assert_eq!(serial_pos.len(), 2);
        assert_eq!(parallel_pos.len(), 2);
        for (left, right) in serial_pos.iter().zip(&parallel_pos) {
            assert_eq!(left.real.len(), right.real.len());
            assert!(!left.real.is_empty());
        }
    }
}
