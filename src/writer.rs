use crate::types::{
    ConFrame, ConFrameBuilder, SECTION_CHARGES, SECTION_DISPLACEMENTS, SECTION_ENERGIES,
    SECTION_FORCES, SECTION_MAGMOMS, SECTION_SPINS, SECTION_SPREADS, SECTION_VELOCITIES,
    encode_fixed_bitmask, meta,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicI32, Ordering};

use crate::fsclass::FsClass;

/// Failure from [`ConFrameWriter`]. I/O stays distinct from format errors
/// so `InvalidUnits` and `InvalidCount` remain distinguishable (CON-error.1).
#[derive(Debug)]
pub enum WriteError {
    Io(io::Error),
    Format(crate::error::ParseError),
}

#[cfg(all(test, loom))]
mod loom_protocol_tests {
    use loom::sync::atomic::{AtomicU64, Ordering};
    use loom::sync::{Arc, Mutex};
    use loom::thread;

    #[test]
    fn relaxed_snapshot_load_is_one_complete_element() {
        loom::model(|| {
            let source = Arc::new(AtomicU64::new(0x3ff0_0000_0000_0000));
            let writer = Arc::clone(&source);
            let store = thread::spawn(move || {
                writer.store(0x4000_0000_0000_0000, Ordering::Relaxed);
            });
            let observed = source.load(Ordering::Relaxed);
            store.join().unwrap();
            assert!(observed == 0x3ff0_0000_0000_0000 || observed == 0x4000_0000_0000_0000);
        });
    }

    #[derive(Clone)]
    struct ModelCache {
        generation: u64,
        identities: Arc<Vec<usize>>,
        retire_identities: Arc<Vec<usize>>,
        coords: bool,
    }

    fn invalidate_if(generation: &AtomicU64, cache: &Mutex<Option<ModelCache>>, identity: usize) {
        generation.fetch_add(1, Ordering::Release);
        let mut slot = cache.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|entry| entry.retire_identities.contains(&identity))
        {
            slot.take();
        } else if let Some(entry) = slot.as_mut() {
            entry.generation = generation.load(Ordering::Acquire);
        }
    }

    fn priced_coords(
        generation: &AtomicU64,
        cache: &Mutex<Option<ModelCache>>,
        identities: &[usize],
    ) -> bool {
        let slot = cache.lock().unwrap();
        let current = generation.load(Ordering::Acquire);
        slot.as_ref().is_some_and(|entry| {
            entry.generation == current && entry.identities.as_slice() == identities && entry.coords
        })
    }

    #[test]
    fn conditional_invalidation_while_pricing_cannot_publish_stale_lengths() {
        loom::model(|| {
            let generation = Arc::new(AtomicU64::new(1));
            let cache = Arc::new(Mutex::new(None::<ModelCache>));
            let (started, wait_started) = loom::sync::mpsc::channel();

            let price_generation = Arc::clone(&generation);
            let price_cache = Arc::clone(&cache);
            let pricing = thread::spawn(move || {
                let before = price_generation.load(Ordering::Acquire);
                started.send(()).unwrap();
                thread::yield_now();
                let mut slot = price_cache.lock().unwrap();
                let after = price_generation.load(Ordering::Acquire);
                if before == after {
                    *slot = Some(ModelCache {
                        generation: after,
                        identities: Arc::new(vec![11]),
                        retire_identities: Arc::new(vec![11]),
                        coords: true,
                    });
                }
            });

            let invalidate_generation = Arc::clone(&generation);
            let invalidate_cache = Arc::clone(&cache);
            let invalidating = thread::spawn(move || {
                wait_started.recv().unwrap();
                invalidate_if(&invalidate_generation, &invalidate_cache, 11);
            });

            pricing.join().unwrap();
            invalidating.join().unwrap();
            assert!(!priced_coords(&generation, &cache, &[11]));
        });
    }

    #[test]
    fn priced_coordinates_require_current_generation_and_full_identity() {
        loom::model(|| {
            let generation = AtomicU64::new(7);
            let cache = Mutex::new(Some(ModelCache {
                generation: 7,
                identities: Arc::new(vec![11, 22]),
                retire_identities: Arc::new(vec![11, 22]),
                coords: true,
            }));
            assert!(priced_coords(&generation, &cache, &[11, 22]));
            assert!(!priced_coords(&generation, &cache, &[11]));
            assert!(!priced_coords(&generation, &cache, &[22, 11]));
            generation.fetch_add(1, Ordering::Release);
            assert!(!priced_coords(&generation, &cache, &[11, 22]));
        });
    }

    #[test]
    fn view_and_source_identities_retire_the_right_entry() {
        loom::model(|| {
            const SOURCE: usize = 11;
            const VIEW: usize = 99;
            let generation = AtomicU64::new(1);
            let cache = Mutex::new(Some(ModelCache {
                generation: 1,
                identities: Arc::new(vec![SOURCE]),
                retire_identities: Arc::new(vec![SOURCE]),
                coords: true,
            }));

            // A source-keyed price survives destruction of its temporary
            // snapshot view, at the new generation.
            invalidate_if(&generation, &cache, VIEW);
            assert!(priced_coords(&generation, &cache, &[SOURCE]));
            invalidate_if(&generation, &cache, SOURCE);
            assert!(!priced_coords(&generation, &cache, &[SOURCE]));

            // Without a source PriceKey, the view itself is the retirement
            // identity and dropping it clears the entry.
            let current = generation.load(Ordering::Acquire);
            *cache.lock().unwrap() = Some(ModelCache {
                generation: current,
                identities: Arc::new(vec![VIEW]),
                retire_identities: Arc::new(vec![VIEW]),
                coords: false,
            });
            invalidate_if(&generation, &cache, VIEW);
            assert!(cache.lock().unwrap().is_none());
        });
    }
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::Io(e) => write!(f, "{e}"),
            WriteError::Format(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WriteError::Io(e) => Some(e),
            WriteError::Format(e) => Some(e),
        }
    }
}

impl From<io::Error> for WriteError {
    fn from(e: io::Error) -> Self {
        WriteError::Io(e)
    }
}

impl From<WriteError> for io::Error {
    fn from(e: WriteError) -> Self {
        match e {
            WriteError::Io(e) => e,
            WriteError::Format(err) => io::Error::new(io::ErrorKind::InvalidData, err.to_string()),
        }
    }
}

/// Numeric text representation for CON frame fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FloatFormat {
    /// A fixed number of digits after the decimal point.
    DecimalPlaces(usize),
    /// The shortest scientific representation preserving each finite f64.
    /// Signed zero is preserved; decimal precision does not limit this mode.
    /// CON-num.6 (D13): the default writer round-trips binary64.
    #[default]
    RoundTrip,
}

/// A writer that can serialize and write `ConFrame` objects to any output stream.
///
/// This struct encapsulates a writer (like a file) and provides a high-level API
/// for writing simulation frames in the `.con` format.
///
/// # Example
/// ```no_run
/// # use std::fs::File;
/// # use readcon_core::types::ConFrame;
/// # use readcon_core::writer::ConFrameWriter;
/// # let frames: Vec<ConFrame> = Vec::new();
/// let mut writer = ConFrameWriter::from_path("output.con").unwrap();
/// writer.extend(frames.iter()).unwrap();
/// ```
pub struct ConFrameWriter<W: Write> {
    writer: BufWriter<W>,
    float_format: FloatFormat,
    /// When true: sort metadata keys in JSON and emit sections in canonical
    /// order (velocities, forces, energies). Opt-in. Float text follows
    /// `float_format` (round-trip unless the caller asked for decimals).
    canonical: bool,
    /// Cache for the JSON metadata line: when consecutive frames share
    /// the same (spec_version, sections-set, metadata) triple the
    /// serialized JSON object is identical, so reusing the cached
    /// string skips the per-frame `serde_json::Map::insert` rebuild
    /// and re-serialisation. Hot for trajectory writes where every
    /// frame has the same `units` / `potential` / `validate` keys.
    metadata_cache: Option<MetadataCacheEntry>,
    /// One frame of CON text. Filled then flushed with a single `write_all`
    /// so the sink is not entered once per atom line.
    scratch: Vec<u8>,
    /// Reused shortest-round-trip buffer (ryu). One per writer, not per float.
    ryu: ryu::Buffer,
    /// Last x/y/z spellings. A value is formatted on the second sight and
    /// copied after that, which is the common lattice column.
    fmt_slot: [FmtSlot; 3],
    /// Workers for one wide coordinate block. One keeps the serial loop.
    atom_workers: usize,
    /// Binding stamp for the next [`Self::write_frame`]. The atoms stay in
    /// `frame`; only the header the writer emits changes.
    bound: Option<BoundHeader>,
    /// Wide-frame rows are formatted on several threads and copied into a
    /// shared mapping of this file. `pwrite` of one inode does not scale.
    stream_file: Option<File>,
    /// Use the shared mapping even below the wide-frame cutoff. Tests compare
    /// that path with a serial write for odd atom counts.
    force_map: bool,
    /// Leave the frame text in `scratch` instead of copying it into `writer`.
    /// The format-only path reads `scratch` back, so the copy was a second
    /// pass over the same bytes.
    keep_scratch: bool,
    /// `scratch` is the caller's exact output. Do not reserve past it.
    exact_scratch: bool,
    /// Put `bound` back after a frame so the next identical header can reuse it.
    /// Only the direct eight-thread writer sets this. The serial writer
    /// rebuilds the header, so its timing stays put.
    keep_bound: bool,
    bound_vel: Option<bool>,
    bound_flags: Option<[bool; 8]>,
    bound_line: Option<String>,
    /// `Some(true)` once a reused header is known to have no lattice vectors.
    bound_no_lattice: Option<bool>,
    /// Frames this writer has taken so far: the 0-based index of the next
    /// frame, which names that frame in a non-finite cell error.
    frame_number: u64,
    /// `(flag, sorted ids)` of the first frame, once one has been written.
    persistent_ids: Option<(bool, Vec<u64>)>,
}

struct BoundHeader {
    meta: BTreeMap<String, Value>,
    spec: u32,
    minor_raw: Option<Box<str>>,
}

/// One column of the round-trip float cache.
#[derive(Clone, Copy)]
struct FmtSlot {
    bits: u64,
    text: [u8; 24],
    len: u8,
    /// 0 empty, 1 seen once, 2 `text` holds the spelling.
    state: u8,
}

impl FmtSlot {
    const fn new() -> Self {
        Self {
            bits: 0,
            text: [0; 24],
            len: 0,
            state: 0,
        }
    }
}

#[derive(Debug)]
struct MetadataCacheEntry {
    /// Snapshot of the inputs that fully determine the serialized JSON
    /// metadata line. Cheap to clone; cheaper than re-serialising the
    /// whole map on every frame.
    spec_version: u32,
    has_velocities: bool,
    has_forces: bool,
    has_energies: bool,
    has_charges: bool,
    has_spins: bool,
    has_magmoms: bool,
    has_displacements: bool,
    has_spreads: bool,
    metadata: std::collections::BTreeMap<String, serde_json::Value>,
    minor_raw: Option<Box<str>>,
    /// Cached serialised metadata line (without trailing newline).
    serialized: String,
}

impl MetadataCacheEntry {
    fn matches(
        &self,
        spec_version: u32,
        sections: [bool; 8],
        metadata: &std::collections::BTreeMap<String, serde_json::Value>,
        minor_raw: Option<&str>,
    ) -> bool {
        let [
            has_velocities,
            has_forces,
            has_energies,
            has_charges,
            has_spins,
            has_magmoms,
            has_displacements,
            has_spreads,
        ] = sections;
        self.spec_version == spec_version
            && self.has_velocities == has_velocities
            && self.has_forces == has_forces
            && self.has_energies == has_energies
            && self.has_charges == has_charges
            && self.has_spins == has_spins
            && self.has_magmoms == has_magmoms
            && self.has_displacements == has_displacements
            && self.has_spreads == has_spreads
            && self.minor_raw.as_deref() == minor_raw
            && self.metadata.len() == metadata.len()
            && self
                .metadata
                .iter()
                .zip(metadata)
                .all(|((ka, a), (kb, b))| ka == kb && metadata_value_eq(a, b))
    }
}

pub(crate) fn serialize_json_object_with_minor_raw(
    obj: serde_json::Map<String, serde_json::Value>,
    minor_raw: Option<&str>,
) -> String {
    match minor_raw {
        None => serde_json::Value::Object(obj).to_string(),
        Some(digits) => {
            let mut out = String::from("{");
            for (idx, (k, v)) in obj.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(
                    &serde_json::to_string(k)
                        .unwrap_or_else(|_| serde_json::Value::String(k.clone()).to_string()),
                );
                out.push(':');
                if k == meta::CON_SPEC_MINOR {
                    out.push_str(digits);
                } else {
                    out.push_str(&v.to_string());
                }
            }
            out.push('}');
            out
        }
    }
}

#[cfg_attr(not(feature = "rpc"), allow(dead_code))]
pub(crate) fn serialize_json_map_with_minor_raw(
    map: &std::collections::BTreeMap<String, serde_json::Value>,
    minor_raw: Option<&str>,
) -> Result<String, serde_json::Error> {
    match minor_raw {
        None => serde_json::to_string(map),
        Some(digits) => {
            let mut out = String::from("{");
            for (idx, (k, v)) in map.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k)?);
                out.push(':');
                if k == meta::CON_SPEC_MINOR {
                    out.push_str(digits);
                } else {
                    out.push_str(&serde_json::to_string(v)?);
                }
            }
            out.push('}');
            Ok(out)
        }
    }
}

// Cache equality preserves the numeric representation, including signed zero,
// throughout nested JSON values.
fn metadata_value_eq(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (a, b) {
        (Value::Number(a), Value::Number(b)) if a.is_f64() && b.is_f64() => {
            a.as_f64().map(f64::to_bits) == b.as_f64().map(f64::to_bits)
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| metadata_value_eq(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| metadata_value_eq(a, b)))
        }
        _ => a == b,
    }
}

/// CON-section.16. Minor 2 and later must list, in `section_arity`, every
/// emitted section that minor 1 does not reserve.
fn require_unreserved_section_arity(
    spec_version: u32,
    minor: u64,
    sections: &[serde_json::Value],
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), WriteError> {
    // Major 4 reserves the table at minor 0. Major 3 reserved it at minor 1.
    let floor = if spec_version >= 4 { 0 } else { 1 };
    if minor <= floor {
        return Ok(());
    }
    for name in sections.iter().filter_map(|value| value.as_str()) {
        if crate::types::reserved_section_value_arity(name).is_some() {
            continue;
        }
        let listed = metadata
            .get(meta::SECTION_ARITY)
            .and_then(|value| value.as_object())
            .and_then(|obj| obj.get(name))
            .and_then(|value| value.as_u64())
            .is_some_and(|n| n >= 1);
        if !listed {
            return Err(WriteError::Format(
                crate::error::ParseError::ValidationError(format!(
                    "a minor above the reserved table must list {name} in section_arity"
                )),
            ));
        }
    }
    Ok(())
}

/// Puts a streamed frame back to the last complete prefix when the
/// write fails after the file has already grown.
struct StreamOut {
    file: File,
    start: u64,
    armed: bool,
}

impl Drop for StreamOut {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = self.file.set_len(self.start);
        let _ = self.file.seek(SeekFrom::Start(self.start));
    }
}

// General implementation for any type that implements `Write`.
impl<W: Write> ConFrameWriter<W> {
    /// Creates a new `ConFrameWriter` that wraps a given writer.
    ///
    /// # Arguments
    ///
    /// * `writer` - Any type that implements `std::io::Write`, e.g., a `File`.
    pub fn new(writer: W) -> Self {
        Self::with_float_format(writer, FloatFormat::default())
    }

    /// Creates a new `ConFrameWriter` with a custom floating-point precision.
    ///
    /// # Arguments
    ///
    /// * `writer` - Any type that implements `std::io::Write`.
    /// * `precision` - Number of decimal places for floating-point output.
    pub fn with_precision(writer: W, precision: usize) -> Self {
        Self::with_float_format(writer, FloatFormat::DecimalPlaces(precision))
    }

    /// Creates a writer with an explicit numeric text representation.
    ///
    /// `FloatFormat::RoundTrip` retains small forces and coordinates exactly.
    /// Metadata floats use the JSON serializer independently of this setting.
    pub fn with_float_format(writer: W, float_format: FloatFormat) -> Self {
        Self {
            writer: BufWriter::new(writer),
            float_format,
            canonical: false,
            metadata_cache: None,
            scratch: Vec::with_capacity(16 * 1024),
            ryu: ryu::Buffer::new(),
            fmt_slot: [FmtSlot::new(); 3],
            atom_workers: 1,
            bound: None,
            stream_file: None,
            force_map: false,
            keep_scratch: false,
            exact_scratch: false,
            keep_bound: false,
            bound_vel: None,
            bound_flags: None,
            bound_line: None,
            bound_no_lattice: None,
            frame_number: 0,
            persistent_ids: None,
        }
    }

    /// CON-id.11. A true `ids_persistent` on any frame requires the same
    /// flag and the same id set on every frame.
    fn note_persistent_ids(&mut self, frame: &crate::types::ConFrame) -> Result<(), WriteError> {
        let flag = frame
            .header
            .metadata
            .ids_persistent_flag()
            .map_err(WriteError::Format)?;
        let mut ids = Vec::new();
        if flag {
            ids = frame.atom_data.iter().map(|atom| atom.atom_id).collect();
            ids.sort_unstable();
            if ids.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(WriteError::Format(
                    crate::error::ParseError::ValidationError(
                        "ids_persistent requires each id once in the frame".into(),
                    ),
                ));
            }
        }
        match &self.persistent_ids {
            None => self.persistent_ids = Some((flag, ids)),
            Some((seen_flag, seen))
                if (*seen_flag || flag) && (!*seen_flag || !flag || seen != &ids) =>
            {
                return Err(WriteError::Format(
                    crate::error::ParseError::ValidationError(
                        "ids_persistent requires the same ids in every frame".into(),
                    ),
                ));
            }
            Some(_) => {}
        }
        Ok(())
    }

    fn retain_scratch(mut self, on: bool) -> Self {
        self.keep_scratch = on;
        self
    }

    /// Format a wide coordinate block on `n` workers.
    ///
    /// `n < 2` leaves the serial loop. The bytes match that loop: each
    /// worker formats a contiguous run of atoms and the runs are joined
    /// in file order.
    pub fn parallel_atoms(mut self, n: usize) -> Self {
        self.atom_workers = n.max(1);
        self
    }

    /// Copy formatted rows into a shared mapping of `stream_file`.
    ///
    /// The wide path does this on its own when a spare physical core is
    /// free. Tests turn it on for short frames so an odd atom count still
    /// takes the mapping, including on a runner with no spare core. A file
    /// on a network filesystem is never mapped.
    pub fn map_rows(mut self, on: bool) -> Self {
        self.force_map = on;
        self
    }

    /// File the mapping copies into. Open it read/write; `map_rows` selects
    /// the mapping even when [`Self::parallel_atoms`] would otherwise `pwrite`.
    pub fn mapped_file(mut self, file: File) -> Self {
        self.stream_file = Some(file);
        self
    }

    /// Opt-in **canonical** serialization: BTree-ordered metadata keys in JSON,
    /// fixed section order. Use for corpus
    /// materialization and content-stable hashes; not required for on-disk fidelity
    /// of spans preserved from `next_with_raw_span`.
    pub fn canonical(mut self, on: bool) -> Self {
        self.set_canonical(on);
        self
    }

    /// Set or clear canonical mode on an existing writer (C ABI / FFI).
    pub fn set_canonical(&mut self, on: bool) {
        self.canonical = on;
        if on {
            self.metadata_cache = None;
        }
    }

    /// Whether canonical serialization is enabled.
    pub fn is_canonical(&self) -> bool {
        self.canonical
    }

    fn refresh_metadata_cache(
        &mut self,
        spec_version: u32,
        metadata: &BTreeMap<String, Value>,
        minor_raw: Option<&str>,
        present: [bool; 8],
    ) -> Result<(), WriteError> {
        let [
            has_vel,
            has_frc,
            has_eng,
            has_chg,
            has_spn,
            has_mm,
            has_dsp,
            has_spr,
        ] = present;
        let cache_hit = !self.canonical
            && self.metadata_cache.as_ref().is_some_and(|c| {
                c.matches(
                    spec_version,
                    [
                        has_vel, has_frc, has_eng, has_chg, has_spn, has_mm, has_dsp, has_spr,
                    ],
                    metadata,
                    minor_raw,
                )
            });
        if cache_hit {
            return Ok(());
        }

        let mut meta_obj = serde_json::Map::new();
        meta_obj.insert(meta::CON_SPEC_VERSION.into(), json!(spec_version));
        let mut sections = Vec::new();
        if has_vel {
            sections.push(json!(SECTION_VELOCITIES));
        }
        if has_frc {
            sections.push(json!(SECTION_FORCES));
        }
        if has_eng {
            sections.push(json!(SECTION_ENERGIES));
        }
        if has_chg {
            sections.push(json!(SECTION_CHARGES));
        }
        if has_spn {
            sections.push(json!(SECTION_SPINS));
        }
        if has_mm {
            sections.push(json!(SECTION_MAGMOMS));
        }
        if has_dsp {
            sections.push(json!(SECTION_DISPLACEMENTS));
        }
        if has_spr {
            sections.push(json!(SECTION_SPREADS));
        }
        let validate = metadata
            .get(meta::VALIDATE)
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !sections.is_empty() || validate {
            meta_obj.insert(meta::SECTIONS.into(), json!(sections));
        }
        for (k, v) in metadata {
            if k == meta::CON_SPEC_VERSION || k == meta::SECTIONS {
                continue;
            }
            meta_obj.insert(k.clone(), v.clone());
        }
        if spec_version >= 3 {
            match meta_obj.get(meta::UNITS) {
                None => {
                    return Err(WriteError::Format(crate::error::ParseError::InvalidUnits(
                        "con_spec_version >= 3 requires units.length and units.energy".into(),
                    )));
                }
                Some(u) => {
                    crate::units::validate_units_metadata_for_version(spec_version, u).map_err(
                        |e| {
                            WriteError::Format(crate::error::ParseError::InvalidUnits(
                                e.to_string(),
                            ))
                        },
                    )?;
                }
            }
        }
        if spec_version >= 2
            && let Some(units) = meta_obj.get(meta::UNITS)
        {
            crate::units::enforce_velocity_precedence(spec_version, units).map_err(|e| {
                WriteError::Format(crate::error::ParseError::InvalidUnits(e.to_string()))
            })?;
        }
        if let Some(u) = meta_obj.get(meta::UNITS).cloned() {
            // D11: an invalid unit fails the write. Do not substitute a default.
            let c = crate::units::canonicalize_units_object_for_version(spec_version, &u).map_err(
                |e| WriteError::Format(crate::error::ParseError::InvalidUnits(e.to_string())),
            )?;
            meta_obj.insert(meta::UNITS.into(), c);
        }
        let minor = if minor_raw.is_some() {
            crate::types::SATURATED_SPEC_MINOR
        } else {
            metadata
                .get(meta::CON_SPEC_MINOR)
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
        };
        if spec_version >= 4 && has_vel {
            let time_ok = meta_obj
                .get(meta::UNITS)
                .and_then(|u| u.get("time"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !time_ok {
                return Err(WriteError::Format(crate::error::ParseError::InvalidUnits(
                    "major >= 4 requires units.time when a velocities section is present".into(),
                )));
            }
        }
        // A minor above the one that reserves the section table lists every
        // other section (CON-section.16). Reserved names need no entry.
        require_unreserved_section_arity(spec_version, minor, &sections, &meta_obj)?;
        let serialized = serialize_json_object_with_minor_raw(meta_obj, minor_raw);
        self.metadata_cache = Some(MetadataCacheEntry {
            spec_version,
            has_velocities: has_vel,
            has_forces: has_frc,
            has_energies: has_eng,
            has_charges: has_chg,
            has_spins: has_spn,
            has_magmoms: has_mm,
            has_displacements: has_dsp,
            has_spreads: has_spr,
            metadata: metadata.clone(),
            minor_raw: minor_raw.map(Box::from),
            serialized,
        });
        Ok(())
    }

    /// Writes `frame` with the binding metadata stamp and the original atoms.
    ///
    /// The stamp is installed for the duration of the write and then put back.
    /// Atoms are not rebuilt.
    pub fn write_frame_binding(&mut self, frame: &mut ConFrame) -> Result<(), WriteError> {
        self.write_frame_bound(frame)
    }

    /// [`Self::write_frame_binding`] without a mutable frame.
    ///
    /// The header the file emits is the binding stamp. `frame`'s atoms and
    /// its stored header are left as the caller passed them, so a wide frame
    /// is not cloned before its rows are formatted.
    pub fn write_frame_bound(&mut self, frame: &ConFrame) -> Result<(), WriteError> {
        let spec = binding_spec(frame);
        let line = frame.header.prebox_header.metadata_line();
        // Energy, neb_bead, and every other metadata key live in the header.
        // A matching atom skeleton is not the same header.
        let (mut incoming, minor_raw) = binding_metadata_with_minor_raw(frame);
        if spec < 4 {
            incoming.remove(meta::CON_SPEC_PATCH);
        }
        let meta_same = self.bound.as_ref().is_some_and(|item| {
            item.spec == spec && item.meta == incoming && item.minor_raw == minor_raw
        });
        // One pass, and only when the bound header will keep the result.
        // The direct write below does its own pass when this is not reused.
        let flags = self.exact_scratch.then(|| frame.section_flags());
        let reuse = self.exact_scratch
            && meta_same
            && self.bound_flags == flags
            && self.bound_line.as_deref() == Some(line);
        if !reuse {
            self.bound = Some(BoundHeader {
                meta: incoming,
                spec,
                minor_raw,
            });
            if self.exact_scratch {
                // The cached JSON also lists the sections. Drop it whenever
                // this frame is not the one that filled the cache.
                if !meta_same || self.bound_flags != flags {
                    self.metadata_cache = None;
                }
                self.bound_flags = flags;
                self.bound_vel = flags.map(|item| item[0]);
                self.bound_line = Some(line.to_string());
                self.bound_no_lattice = None;
            }
        }
        self.keep_bound = self.exact_scratch;
        self.write_frame(frame)
    }

    /// Writes a single `ConFrame` to the output stream.
    pub fn write_frame(&mut self, frame: &ConFrame) -> Result<(), WriteError> {
        let zero_frame = frame.header.natm_types == 0
            && frame.atom_data.is_empty()
            && frame.header.natms_per_type.is_empty()
            && frame.header.masses_per_type.is_empty();
        if zero_frame && !frame.header.sections.is_empty() {
            return Err(WriteError::Format(crate::error::ParseError::InvalidCount(
                "a zero-atom frame cannot declare sections".into(),
            )));
        }
        if !zero_frame
            && (frame.header.natm_types == 0
                || frame.atom_data.is_empty()
                || frame.header.natms_per_type.contains(&0))
        {
            return Err(WriteError::Format(crate::error::ParseError::InvalidCount(
                "each per-type count must be >= 1".into(),
            )));
        }
        // The component loops slice the atom list by these counts. A header
        // that no longer matches the atoms, say after an atom was removed,
        // is an error and not an out-of-range slice.
        let declared = frame
            .header
            .natms_per_type
            .iter()
            .try_fold(0usize, |sum, &count| sum.checked_add(count));
        if declared != Some(frame.atom_data.len()) {
            return Err(WriteError::Format(crate::error::ParseError::InvalidCount(
                format!(
                    "natms_per_type declares {} atoms but the frame holds {}",
                    declared
                        .map_or_else(|| "an overflowing number of".to_string(), |n| n.to_string()),
                    frame.atom_data.len()
                ),
            )));
        }
        check_position_rows(frame)?;
        // A uniform trajectory either has lattice vectors on every frame
        // or on none. The first frame decides; the rest read lines 3-4.
        let (boxl, angles) = if self.keep_bound && self.bound_no_lattice == Some(true) {
            (frame.header.boxl, frame.header.angles)
        } else {
            match frame.header.lattice_vectors() {
                Some(vecs) => {
                    self.bound_no_lattice = Some(false);
                    crate::types::lengths_and_angles(vecs)
                }
                None => {
                    self.bound_no_lattice = Some(true);
                    (frame.header.boxl, frame.header.angles)
                }
            }
        };
        // A cell that is not finite is never written: the line would read
        // back as NaN or inf, which a reader rejects. Six comparisons per
        // frame, before this call takes any state of the writer.
        crate::types::check_cell_finite(&boxl, "boxl", &angles, "angles")
            .map_err(|error| WriteError::Format(error.in_frame(self.frame_number)))?;
        self.frame_number += 1;
        #[cfg(feature = "parallel")]
        let parallel_rows = self.atom_workers >= 2 && frame.atom_data.len() >= WIDE_ATOM_GRAIN;
        #[cfg(not(feature = "parallel"))]
        let parallel_rows = false;
        // The direct writer already required dense ids while pricing the
        // trajectory. Scanning them again was on the 8-thread wall.
        self.note_persistent_ids(frame)?;
        // A frame read from a file keeps the ids it had, including repeats
        // (CON-id.13). A frame built in memory must still emit unique ids
        // (CON-id.3).
        // A coordinate frame's ids are `0..n`. That walk already touches
        // every atom, so it also reads the tail word and records any
        // private section. The write does not load those words again.
        // When every tail is plain the section decision is the columns alone.
        let mut scanned_flags = None;
        if !self.exact_scratch && !frame.header.ids_from_file {
            if parallel_rows {
                // Ids are unique across the whole frame. A per-component pass
                // treats an id that restarts at the next element as dense.
                if !ids_are_dense(&frame.atom_data, self.atom_workers) {
                    ensure_unique_ids(&frame.atom_data, self.atom_workers)?;
                }
            } else {
                let covered = frame.covered_sections();
                match crate::types::serial_id_tails(&frame.atom_data, covered) {
                    crate::types::SerialIdTails::Dense(flags) => {
                        scanned_flags = Some(flags);
                    }
                    crate::types::SerialIdTails::Gap(flags) => {
                        ensure_unique_ids(&frame.atom_data, 1)?;
                        scanned_flags = Some(flags);
                    }
                }
            }
        }
        let prec = self.float_format;
        let stream_file = self.stream_file.take();
        let keep_bound = self.keep_bound;
        let bound = self.bound.take();
        let spec_version = bound
            .as_ref()
            .map(|item| item.spec)
            .unwrap_or(frame.header.spec_version);
        // Columns, or the private sections recorded by the id walk above.
        // A plain coordinate frame's flags are the columns alone.
        let section_flags = if keep_bound {
            self.bound_flags.unwrap_or_else(|| frame.section_flags())
        } else if let Some(flags) = scanned_flags {
            debug_assert_eq!(flags, frame.section_flags());
            flags
        } else {
            frame.section_flags()
        };
        // The direct writer keeps one header for a uniform trajectory.
        // Rebuilding the map on every frame showed up in the 8-thread wall.
        let skip_refresh = keep_bound && self.metadata_cache.is_some();
        if !skip_refresh {
            let owned_meta;
            let (metadata, minor_raw) = if let Some(item) = bound.as_ref() {
                (&item.meta, item.minor_raw.as_deref())
            } else {
                owned_meta = frame.header.metadata.to_map();
                (&owned_meta, frame.header.metadata.huge_minor_raw())
            };
            if spec_version >= 2 {
                self.refresh_metadata_cache(spec_version, metadata, minor_raw, section_flags)?;
            }
        }
        if keep_bound {
            self.bound = bound;
        }
        let atoms = frame.atom_data.len();
        let [
            has_vel,
            has_frc,
            has_eng,
            has_chg,
            has_spn,
            has_mm,
            has_dsp,
            has_spr,
        ] = section_flags;
        let mut blocks = 1usize;
        if has_vel {
            blocks += 1;
        }
        if has_frc {
            blocks += 1;
        }
        if has_eng {
            blocks += 1;
        }
        if has_chg {
            blocks += 1;
        }
        if has_spn {
            blocks += 1;
        }
        if has_mm {
            blocks += 1;
        }
        if has_dsp {
            blocks += 1;
        }
        if has_spr {
            blocks += 1;
        }
        let mut stream_out = match stream_file {
            Some(mut file) => {
                let start = file.stream_position().map_err(WriteError::Io)?;
                Some(StreamOut {
                    file,
                    start,
                    armed: true,
                })
            }
            None => None,
        };
        if !self.keep_scratch {
            self.scratch.clear();
        }
        // An exact output slice is already the size of the frame text.
        // Reserving the loose upper bound would reallocate that slice.
        if !self.exact_scratch {
            self.scratch
                .reserve(256 + atoms.saturating_mul(64).saturating_mul(blocks));
        }
        push_str_line(&mut self.scratch, &frame.header.prebox_header.user);
        if spec_version < 2 {
            // Spec 1 line 2 is free text. Do not re-emit JSON major 0 or 1 (D15).
            push_str_line(
                &mut self.scratch,
                frame.header.prebox_header.metadata_line(),
            );
        } else {
            let line = self
                .metadata_cache
                .as_ref()
                .ok_or_else(|| {
                    WriteError::Format(crate::error::ParseError::ValidationError(
                        "metadata cache missing".into(),
                    ))
                })?
                .serialized
                .as_bytes();
            self.scratch.extend_from_slice(line);
            self.scratch.push(b'\n');
        }
        {
            let buf = &mut self.scratch;
            let ryu = &mut self.ryu;
            let slots = &mut self.fmt_slot;

            // --- Write the 9-line Header ---
            push_f64(buf, ryu, boxl[0], prec);
            buf.push(b' ');
            push_f64(buf, ryu, boxl[1], prec);
            buf.push(b' ');
            push_f64(buf, ryu, boxl[2], prec);
            buf.push(b'\n');
            push_f64(buf, ryu, angles[0], prec);
            buf.push(b' ');
            push_f64(buf, ryu, angles[1], prec);
            buf.push(b' ');
            push_f64(buf, ryu, angles[2], prec);
            buf.push(b'\n');
            push_str_line(buf, &frame.header.postbox_header[0]);
            push_str_line(buf, &frame.header.postbox_header[1]);
            push_u64(buf, frame.header.natm_types as u64);
            buf.push(b'\n');

            for (i, n) in frame.header.natms_per_type.iter().enumerate() {
                if i > 0 {
                    buf.push(b' ');
                }
                push_u64(buf, *n as u64);
            }
            buf.push(b'\n');

            for (i, m) in frame.header.masses_per_type.iter().enumerate() {
                if i > 0 {
                    buf.push(b' ');
                }
                push_f64(buf, ryu, *m, prec);
            }
            buf.push(b'\n');

            // --- Write the Atom Data ---
            // Velocities are formatted in this same pass. The section is
            // still emitted after every coordinate block, so the bytes
            // match a second scan.
            let save_velocity = has_vel;
            let direct_velocity = save_velocity && self.atom_workers < 2 && !self.force_map;
            // One buffer per component, kept on this thread. A fresh Vec
            // for every frame was an allocation on the velocity write.
            std::thread_local! {
                static VEL_ROWS: std::cell::RefCell<Vec<Vec<u8>>> =
                    const { std::cell::RefCell::new(Vec::new()) };
            }
            struct RestoreRows(Vec<Vec<u8>>);
            impl Drop for RestoreRows {
                fn drop(&mut self) {
                    let rows = std::mem::take(&mut self.0);
                    VEL_ROWS.with(|cell| *cell.borrow_mut() = rows);
                }
            }
            let mut velocity_rows = if direct_velocity {
                None
            } else {
                Some(RestoreRows(VEL_ROWS.with(|cell| cell.take())))
            };
            if let Some(velocity_rows) = velocity_rows.as_mut() {
                let ntypes = frame.header.natms_per_type.len();
                if velocity_rows.0.len() < ntypes {
                    velocity_rows.0.resize_with(ntypes, Vec::new);
                }
                for row in &mut velocity_rows.0 {
                    row.clear();
                }
            }
            let coord_buf = frame_coords(frame)?;
            let mut atom_idx_offset = 0;
            for (type_idx, &num_atoms_in_type) in frame.header.natms_per_type.iter().enumerate() {
                let symbol = &frame.atom_data[atom_idx_offset].symbol;
                push_str_line(buf, symbol);
                push_component_line(buf, "Coordinates of Component", type_idx);

                let mapped = self.force_map
                    || (self.atom_workers >= 2 && num_atoms_in_type >= WIDE_ATOM_GRAIN);
                append_coord_rows(
                    buf,
                    LineFmt { ryu, slots },
                    &frame.atom_data[atom_idx_offset..atom_idx_offset + num_atoms_in_type],
                    &coord_buf[atom_idx_offset * 3..(atom_idx_offset + num_atoms_in_type) * 3],
                    prec,
                    spec_version,
                    self.atom_workers,
                    AppendOut {
                        mapped,
                        force_map: self.force_map,
                        stream: stream_out.as_mut().map(|out| &mut out.file),
                        vel: if save_velocity && !direct_velocity {
                            velocity_rows.as_mut().map(|rows| &mut rows.0[type_idx])
                        } else {
                            None
                        },
                    },
                )?;
                atom_idx_offset += num_atoms_in_type;
            }

            // --- Write optional velocity section ---
            if has_vel {
                buf.push(b'\n');

                let mut vel_idx_offset = 0;
                for (type_idx, &num_atoms_in_type) in frame.header.natms_per_type.iter().enumerate()
                {
                    let symbol = &frame.atom_data[vel_idx_offset].symbol;
                    push_str_line(buf, symbol);
                    push_component_line(buf, "Velocities of Component", type_idx);
                    let atoms =
                        &frame.atom_data[vel_idx_offset..vel_idx_offset + num_atoms_in_type];
                    if direct_velocity {
                        append_velocity_lines(buf, ryu, atoms, prec, spec_version);
                    } else if let Some(rows) = velocity_rows.as_ref() {
                        buf.extend_from_slice(&rows.0[type_idx]);
                    }
                    vel_idx_offset += num_atoms_in_type;
                }
            }

            // --- Write optional force section ---
            if has_frc {
                buf.push(b'\n');

                let mut force_idx_offset = 0;
                for (type_idx, &num_atoms_in_type) in frame.header.natms_per_type.iter().enumerate()
                {
                    let symbol = &frame.atom_data[force_idx_offset].symbol;
                    push_str_line(buf, symbol);
                    push_component_line(buf, "Forces of Component", type_idx);

                    for i in 0..num_atoms_in_type {
                        let atom = &frame.atom_data[force_idx_offset + i];
                        let [fx, fy, fz] = atom.force().unwrap_or([0.0; 3]);
                        push_xyz_line(
                            buf,
                            ryu,
                            slots,
                            [fx, fy, fz],
                            prec,
                            written_fixed_flag(atom.fixed(), spec_version),
                            atom.atom_id,
                        );
                    }
                    force_idx_offset += num_atoms_in_type;
                }
            }

            // --- Write optional energies section ---
            if has_eng {
                buf.push(b'\n');

                let mut energy_idx_offset = 0;
                for (type_idx, &num_atoms_in_type) in frame.header.natms_per_type.iter().enumerate()
                {
                    let symbol = &frame.atom_data[energy_idx_offset].symbol;
                    push_str_line(buf, symbol);
                    push_component_line(buf, "Energies of Component", type_idx);

                    for i in 0..num_atoms_in_type {
                        let atom = &frame.atom_data[energy_idx_offset + i];
                        let e = atom.energy().unwrap_or(0.0);
                        push_scalar_line(
                            buf,
                            ryu,
                            slots,
                            e,
                            prec,
                            written_fixed_flag(atom.fixed(), spec_version),
                            atom.atom_id,
                        );
                    }
                    energy_idx_offset += num_atoms_in_type;
                }
            }

            if has_chg {
                buf.push(b'\n');
                let mut off = 0;
                for (type_idx, &num_atoms_in_type) in frame.header.natms_per_type.iter().enumerate()
                {
                    let symbol = &frame.atom_data[off].symbol;
                    push_str_line(buf, symbol);
                    push_component_line(buf, "Charges of Component", type_idx);
                    for i in 0..num_atoms_in_type {
                        let atom = &frame.atom_data[off + i];
                        let q = atom.charge().unwrap_or(0.0);
                        push_scalar_line(
                            buf,
                            ryu,
                            slots,
                            q,
                            prec,
                            written_fixed_flag(atom.fixed(), spec_version),
                            atom.atom_id,
                        );
                    }
                    off += num_atoms_in_type;
                }
            }

            if has_spn {
                buf.push(b'\n');
                let mut off = 0;
                for (type_idx, &num_atoms_in_type) in frame.header.natms_per_type.iter().enumerate()
                {
                    let symbol = &frame.atom_data[off].symbol;
                    push_str_line(buf, symbol);
                    push_component_line(buf, "Spins of Component", type_idx);
                    for i in 0..num_atoms_in_type {
                        let atom = &frame.atom_data[off + i];
                        let s = atom.spin().unwrap_or(0.0);
                        push_scalar_line(
                            buf,
                            ryu,
                            slots,
                            s,
                            prec,
                            written_fixed_flag(atom.fixed(), spec_version),
                            atom.atom_id,
                        );
                    }
                    off += num_atoms_in_type;
                }
            }

            if has_mm {
                buf.push(b'\n');
                let mut off = 0;
                for (type_idx, &num_atoms_in_type) in frame.header.natms_per_type.iter().enumerate()
                {
                    let symbol = &frame.atom_data[off].symbol;
                    push_str_line(buf, symbol);
                    push_component_line(buf, "Magmoms of Component", type_idx);
                    for i in 0..num_atoms_in_type {
                        let atom = &frame.atom_data[off + i];
                        let [mx, my, mz] = atom.magmom().unwrap_or([0.0; 3]);
                        push_xyz_line(
                            buf,
                            ryu,
                            slots,
                            [mx, my, mz],
                            prec,
                            written_fixed_flag(atom.fixed(), spec_version),
                            atom.atom_id,
                        );
                    }
                    off += num_atoms_in_type;
                }
            }

            if has_dsp {
                buf.push(b'\n');
                let mut off = 0;
                for (type_idx, &num_atoms_in_type) in frame.header.natms_per_type.iter().enumerate()
                {
                    let symbol = &frame.atom_data[off].symbol;
                    push_str_line(buf, symbol);
                    push_component_line(buf, "Displacements of Component", type_idx);
                    for i in 0..num_atoms_in_type {
                        let atom = &frame.atom_data[off + i];
                        let [dx, dy, dz] = atom.displacement().unwrap_or([0.0; 3]);
                        push_xyz_line(
                            buf,
                            ryu,
                            slots,
                            [dx, dy, dz],
                            prec,
                            written_fixed_flag(atom.fixed(), spec_version),
                            atom.atom_id,
                        );
                    }
                    off += num_atoms_in_type;
                }
            }

            if has_spr {
                buf.push(b'\n');
                let mut off = 0;
                for (type_idx, &num_atoms_in_type) in frame.header.natms_per_type.iter().enumerate()
                {
                    let symbol = &frame.atom_data[off].symbol;
                    push_str_line(buf, symbol);
                    push_component_line(buf, "Spreads of Component", type_idx);
                    for i in 0..num_atoms_in_type {
                        let atom = &frame.atom_data[off + i];
                        let [sx, sy, sz] = atom.spread().unwrap_or([0.0; 3]);
                        if !crate::types::spread_row_ok([sx, sy, sz]) {
                            let err = if sx.is_finite() && sy.is_finite() && sz.is_finite() {
                                crate::types::invalid_spread(off + i)
                            } else {
                                crate::error::ParseError::NonFiniteValue(format!(
                                    "spreads atom {}",
                                    off + i
                                ))
                            };
                            return Err(WriteError::Format(err));
                        }
                        push_xyz_line(
                            buf,
                            ryu,
                            slots,
                            [sx, sy, sz],
                            prec,
                            written_fixed_flag(atom.fixed(), spec_version),
                            atom.atom_id,
                        );
                    }
                    off += num_atoms_in_type;
                }
            }
        }

        if self.keep_scratch {
            if let Some(out) = stream_out.as_mut() {
                out.armed = false;
            }
            return Ok(());
        }
        if let Some(out) = stream_out.as_mut() {
            if !self.scratch.is_empty() {
                out.file.write_all(&self.scratch)?;
                self.scratch.clear();
            }
            // Closing a duplicate can take the only report of a late error.
            crate::fsclass::settle(&out.file)?;
            out.armed = false;
        } else if self.scratch.len() >= 64 * 1024 {
            // BufWriter would copy this frame through an 8 KiB buffer.
            self.writer.flush()?;
            self.writer.get_mut().write_all(&self.scratch)?;
        } else {
            self.writer.write_all(&self.scratch)?;
        }
        Ok(())
    }

    /// Flushes buffered frames to the underlying writer.
    ///
    /// `write_frame` fills a buffer and does not always reach the sink.
    /// After `flush` returns, a reader sees a complete, parseable prefix.
    /// Dropping the writer flushes as well.
    pub fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }

    /// Writes all frames from an iterator to the output stream.
    ///
    /// This is the most convenient way to write a multi-frame file.
    pub fn extend<'a>(
        &mut self,
        frames: impl Iterator<Item = &'a ConFrame>,
    ) -> Result<(), WriteError> {
        for frame in frames {
            self.write_frame(frame)?;
        }
        Ok(())
    }
}

fn ids_are_dense(atoms: &[crate::types::AtomDatum], workers: usize) -> bool {
    let n = atoms.len();
    if workers < 2 || n < WIDE_ATOM_GRAIN {
        return atoms
            .iter()
            .enumerate()
            .all(|(index, atom)| atom.atom_id == index as u64);
    }
    #[cfg(feature = "parallel")]
    {
        let chunk = n.div_ceil(workers);
        crate::parser::on_pool(workers, || {
            use rayon::prelude::*;
            atoms.par_chunks(chunk).enumerate().all(|(index, group)| {
                let base = index * chunk;
                group
                    .iter()
                    .enumerate()
                    .all(|(offset, atom)| atom.atom_id == (base + offset) as u64)
            })
        })
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = workers;
        atoms
            .iter()
            .enumerate()
            .all(|(index, atom)| atom.atom_id == index as u64)
    }
}

fn ensure_unique_ids(atoms: &[crate::types::AtomDatum], workers: usize) -> Result<(), WriteError> {
    let n = atoms.len();
    if n == 0 {
        return Ok(());
    }
    // Trajectory frames usually number atoms 0..n-1. That needs no set.
    if ids_are_dense(atoms, workers) {
        return Ok(());
    }
    let mut seen_ids = std::collections::HashSet::with_capacity(n);
    for atom in atoms {
        if !seen_ids.insert(atom.atom_id) {
            return Err(WriteError::Format(
                crate::error::ParseError::ValidationError(format!(
                    "atom id {} is repeated in the frame",
                    atom.atom_id
                )),
            ));
        }
    }
    Ok(())
}

#[inline]
fn written_fixed_flag(fixed: [bool; 3], spec_version: u32) -> u8 {
    if spec_version < 2 {
        if fixed.iter().any(|axis| *axis) { 1 } else { 0 }
    } else {
        encode_fixed_bitmask(fixed)
    }
}

/// Two ASCII digits for `0..100`, indexed by `n * 2`.
const DIGIT_PAIRS: &[u8; 200] = b"00010203040506070809101112131415161718192021222324252627282930313233343536373839404142434445464748495051525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899";

#[inline]
fn push_u64(buf: &mut Vec<u8>, n: u64) {
    // Spell straight into the spare tail. A stack buffer plus
    // `extend_from_slice` called memcpy for every atom id.
    let width = count_digits(n) as usize;
    let start = buf.len();
    if buf.capacity() - start < width {
        buf.reserve(width);
    }
    unsafe {
        let dst = buf.as_mut_ptr().add(start);
        write_digit_width(std::slice::from_raw_parts_mut(dst, width), n);
        buf.set_len(start + width);
    }
}

fn push_str_line(buf: &mut Vec<u8>, text: &str) {
    buf.extend_from_slice(text.as_bytes());
    buf.push(b'\n');
}

fn push_component_line(buf: &mut Vec<u8>, label: &str, index: usize) {
    buf.extend_from_slice(label.as_bytes());
    buf.push(b' ');
    push_u64(buf, (index + 1) as u64);
    buf.push(b'\n');
}

#[inline]
fn push_f64(buf: &mut Vec<u8>, ryu: &mut ryu::Buffer, value: f64, format: FloatFormat) {
    match format {
        FloatFormat::DecimalPlaces(precision) => push_f64_prec(buf, value, precision),
        FloatFormat::RoundTrip => push_round_trip(buf, ryu, None, value),
    }
}

/// Shortest round-trip spelling. Finite values are written with `ryu::raw`
/// straight into `buf`. `slot` remembers a column so a repeated lattice
/// value is copied instead of formatted again.
#[inline]
fn push_round_trip(
    buf: &mut Vec<u8>,
    ryu: &mut ryu::Buffer,
    slot: Option<&mut FmtSlot>,
    value: f64,
) {
    if !value.is_finite() {
        let text = ryu.format(value);
        buf.extend_from_slice(text.as_bytes());
        return;
    }
    if let Some(slot) = slot {
        let bits = value.to_bits();
        if slot.bits == bits {
            if slot.state == 2 {
                buf.extend_from_slice(&slot.text[..slot.len as usize]);
                return;
            }
            if slot.state == 1 {
                let n = unsafe { ryu::raw::format64(value, slot.text.as_mut_ptr()) };
                debug_assert!(n <= 24);
                slot.len = n as u8;
                slot.state = 2;
                buf.extend_from_slice(&slot.text[..n]);
                return;
            }
        }
        write_finite(buf, value);
        slot.bits = bits;
        slot.state = 1;
        return;
    }
    write_finite(buf, value);
}

#[inline]
fn write_finite(buf: &mut Vec<u8>, value: f64) {
    // Thirty-two bytes covers the longest fixed decimal this path emits.
    // An exact frame slice often has less room left than that, and growing
    // it would move the bytes off the mapping, so a short tail uses a
    // stack slot and copies only the finished spelling.
    let spare = buf.capacity() - buf.len();
    if spare >= 32 {
        let start = buf.len();
        let n = unsafe {
            let dst = std::slice::from_raw_parts_mut(buf.as_mut_ptr().add(start), spare);
            match encode_fixed_decimal(value, dst) {
                Some(n) => n,
                None => ryu::raw::format64(value, dst.as_mut_ptr()),
            }
        };
        debug_assert!(n <= 24);
        unsafe { buf.set_len(start + n) };
        return;
    }
    if let Some((bytes, n)) = encode_fixed_decimal_into(value) {
        buf.extend_from_slice(&bytes[..n]);
        return;
    }
    let mut tmp = [0u8; 24];
    let n = unsafe { ryu::raw::format64(value, tmp.as_mut_ptr()) };
    debug_assert!(n <= 24);
    buf.extend_from_slice(&tmp[..n]);
}

/// Byte length of one round-trip spelling. Matches [`push_round_trip`].
fn round_trip_width(value: f64) -> usize {
    if !value.is_finite() {
        return ryu::Buffer::new().format(value).len();
    }
    let bits = value.to_bits();
    let sign = bits >> 63 != 0;
    let mag = f64::from_bits(bits & !(1u64 << 63));
    if let Some(n) = fixed_decimal_width(mag, sign) {
        return n;
    }
    if let Some((_, n)) = encode_fixed_decimal_into(value) {
        return n;
    }
    let mut tmp = [0u8; 24];
    unsafe { ryu::raw::format64(value, tmp.as_mut_ptr()) }
}

/// Length of [`encode_fixed_decimal`] when the value is an exact decimal
/// of at most six digits. `None` leaves the general formatter to measure.
fn fixed_decimal_width(mag: f64, sign: bool) -> Option<usize> {
    let sign_len = usize::from(sign);
    if mag == 0.0 {
        return Some(sign_len + 3);
    }
    let (n, places) = fixed_decimal_parts(mag)?;
    Some(sign_len + fixed_digits_len(n, places))
}

/// Shortest fixed decimal that matches `ryu`, when the value is an exact
/// integer or an exact fraction of at most six digits and ryu would not
/// switch to scientific form. `None` leaves the general formatter to run.
fn encode_fixed_decimal_into(value: f64) -> Option<([u8; 32], usize)> {
    let mut out = [0u8; 32];
    let n = encode_fixed_decimal(value, &mut out[..])?;
    Some((out, n))
}

/// The integer `k` near `scaled` whose quotient `k / scale` is `mag`
/// and whose exact distance to `mag * scale` is the smallest.
///
/// `mag * scale` rounded to f64 can land on the farther of two decimals
/// that parse back to `mag`. ryu prints the closer one.
#[inline]
fn closest_decimal(mag: f64, scaled: f64, scale: u64) -> Option<u64> {
    if !scaled.is_finite() || scaled > 1e16 {
        return None;
    }
    let center_f64 = round_half_away(scaled);
    let limit = (scale as u128) / 2;
    if scale == 1_000_000 && mag < 1_048_576.0 {
        if (scaled - center_f64).abs() > 0.001 {
            return None;
        }
        let center = unsafe { center_f64.to_int_unchecked::<u64>() };
        let metric = DecimalMetric::new(mag, scale);
        return (metric.distance(center) < limit).then_some(center);
    }
    let center = unsafe { center_f64.to_int_unchecked::<u64>() };
    // Dividing the integer back in f64 is not the parse of the decimal.
    // A spelling round-trips when it is closer than half an ulp, which is
    // `scale / 2` in these units. The f64 product can sit two integers off
    // the closer spelling.
    let metric = DecimalMetric::new(mag, scale);
    // Parsed short decimals very often become an integer again at their
    // original scale. Below 2^52 the rounded product is less than half an
    // integer from the exact product, so this is its nearest integer. Avoid
    // probing four neighbours in this common coordinate path.
    if scaled.fract() == 0.0 && scaled < 4_503_599_627_370_496.0 && metric.distance(center) < limit
    {
        return Some(center);
    }
    let mut best: Option<(u64, u128)> = None;
    for delta in -2i64..=2 {
        let k = center as i64 + delta;
        if k < 0 {
            continue;
        }
        let k = k as u64;
        let dist = metric.distance(k);
        if dist >= limit {
            continue;
        }
        let replace = match best {
            None => true,
            Some((_, best_dist)) if dist < best_dist => true,
            // A tie is the even last digit, which is what ryu prints.
            Some((best_k, best_dist))
                if dist == best_dist && best_k % 2 == 1 && k.is_multiple_of(2) =>
            {
                true
            }
            _ => false,
        };
        if replace {
            best = Some((k, dist));
        }
    }
    best.map(|(k, _)| k)
}

/// Exact `mag * scale`, retained while nearby decimal candidates are tested.
struct DecimalMetric {
    num: u128,
    exp: i32,
}

impl DecimalMetric {
    #[inline]
    fn new(mag: f64, scale: u64) -> Self {
        let bits = mag.to_bits();
        let field = ((bits >> 52) & 0x7ff) as i32;
        let (sig, exp) = if field == 0 {
            ((bits & ((1u64 << 52) - 1)) as u128, -1022 - 52)
        } else {
            (
                ((bits & ((1u64 << 52) - 1)) | (1u64 << 52)) as u128,
                field - 1023 - 52,
            )
        };
        Self {
            num: sig * scale as u128,
            exp,
        }
    }

    /// `|mag * scale - k|` in units of the binary place of `mag`.
    #[inline]
    fn distance(&self, k: u64) -> u128 {
        if self.exp >= 0 {
            if self.exp >= 128 {
                return u128::MAX;
            }
            return (self.num << self.exp).abs_diff(k as u128);
        }
        let shift = (-self.exp) as u32;
        if shift >= 128 {
            return if k == 0 { self.num } else { u128::MAX };
        }
        self.num.abs_diff((k as u128) << shift)
    }
}

/// Round a non-negative finite `scaled` half away from zero.
///
/// Values up to 2^53 use integer truncation, which matches `f64::round`
/// there. Larger values, still at most 1e16, use the libm rounding.
#[inline]
fn round_half_away(scaled: f64) -> f64 {
    const EXACT_INT: f64 = 9007199254740992.0;
    if scaled <= EXACT_INT {
        // `scaled` is finite and in `0.0..=2^53`, so the truncation fits.
        let trunc = unsafe { scaled.to_int_unchecked::<u64>() };
        let frac = scaled - trunc as f64;
        if frac >= 0.5 {
            (trunc + 1) as f64
        } else {
            trunc as f64
        }
    } else {
        scaled.round()
    }
}

/// `Some(n)` when `mag` is an integer in `1 .. 1e16`.
///
/// The exponent bits reject fractions without a saturating float-to-int.
#[inline]
fn exact_small_integer(mag: f64) -> Option<u64> {
    let bits = mag.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
    if !(0..=53).contains(&exp) {
        return None;
    }
    if exp < 52 {
        let frac = bits & ((1u64 << 52) - 1);
        let shift = (52 - exp) as u32;
        if frac & ((1u64 << shift) - 1) != 0 {
            return None;
        }
    }
    // The exponent gate puts `mag` in `1.0 .. 2^54`.
    let n = unsafe { mag.to_int_unchecked::<u64>() };
    if n < 10_000_000_000_000_000 && (n as f64).to_bits() == bits {
        Some(n)
    } else {
        None
    }
}

/// `(digits, decimal places)` of the shortest exact decimal of at most
/// six places, or `None` when [`encode_fixed_decimal`] must refuse.
#[inline]
fn fixed_decimal_parts(mag: f64) -> Option<(u64, u32)> {
    if let Some(n) = exact_small_integer(mag) {
        return Some((n, 0));
    }
    // An exact k-place decimal with k <= 6 is exact at 6 places too,
    // while 1e6 still fits. Coordinates land in this range.
    let scaled = mag * 1_000_000.0;
    if scaled <= 9007199254740992.0 {
        return accept_million(mag, scaled);
    }
    if scaled.is_finite() && scaled <= 1e16 {
        return accept_scaled(mag, scaled, 1_000_000.0, 6);
    }
    parts_below_million(mag)
}

/// Six-place probe for `scaled = mag * 1e6` at most 2^53.
#[inline]
fn accept_million(mag: f64, scaled: f64) -> Option<(u64, u32)> {
    let n = closest_decimal(mag, scaled, 1_000_000)?;
    let (n, places) = shorten(mag, n, 6);
    if places == 0 {
        return Some((n, 0));
    }
    let kk = count_digits(n) as i32 - places as i32;
    if kk > -5 && kk <= 16 {
        Some((n, places))
    } else {
        None
    }
}

/// Drop trailing zeros, then a decimal place when a shorter spelling
/// still round-trips. ryu keeps the shortest of those.
#[inline]
fn shorten(mag: f64, mut n: u64, mut places: u32) -> (u64, u32) {
    loop {
        while places > 0 && n.is_multiple_of(10) {
            n /= 10;
            places -= 1;
        }
        if places == 0 || mag < 8_589_934_592.0 {
            return (n, places);
        }
        let scale = 10u64.pow(places - 1);
        let base = n / 10;
        let limit = (scale as u128) / 2;
        let metric = DecimalMetric::new(mag, scale);
        let mut best: Option<(u64, u128)> = None;
        for k in [base.saturating_sub(1), base, base.saturating_add(1)] {
            let dist = metric.distance(k);
            if dist >= limit {
                continue;
            }
            let replace = match best {
                None => true,
                Some((_, best_dist)) if dist < best_dist => true,
                Some((best_k, best_dist)) if dist == best_dist && best_k % 2 == 1 && k % 2 == 0 => {
                    true
                }
                _ => false,
            };
            if replace {
                best = Some((k, dist));
            }
        }
        let Some((k, _)) = best else {
            return (n, places);
        };
        if fixed_digits_len(k, places - 1) >= fixed_digits_len(n, places) {
            return (n, places);
        }
        n = k;
        places -= 1;
    }
}

/// `mag * 1e6` overflowed. A shorter scale can still be exact.
#[inline(never)]
fn parts_below_million(mag: f64) -> Option<(u64, u32)> {
    let mut scale = 10.0f64;
    for d in 1u32..=5 {
        let scaled = mag * scale;
        if !scaled.is_finite() || scaled > 1e16 {
            break;
        }
        if let Some(parts) = accept_scaled(mag, scaled, scale, d) {
            return Some(parts);
        }
        scale *= 10.0;
    }
    None
}

fn accept_scaled(mag: f64, scaled: f64, scale: f64, places: u32) -> Option<(u64, u32)> {
    let scale_int = scale as u64;
    let n = closest_decimal(mag, scaled, scale_int)?;
    let (n, places) = shorten(mag, n, places);
    if places == 0 {
        if n >= 10u64.pow(16) {
            return None;
        }
        return Some((n, 0));
    }
    let digits = count_digits(n);
    let kk = digits as i32 - places as i32;
    if !(kk > -5 && kk <= 16) {
        return None;
    }
    Some((n, places))
}

#[inline]
fn encode_fixed_decimal(value: f64, out: &mut [u8]) -> Option<usize> {
    let bits = value.to_bits();
    let sign = bits >> 63 != 0;
    let mag = f64::from_bits(bits & !(1u64 << 63));
    if mag == 0.0 {
        let text: &[u8] = if sign { b"-0.0" } else { b"0.0" };
        out[..text.len()].copy_from_slice(text);
        return Some(text.len());
    }
    let (n, places) = fixed_decimal_parts(mag)?;
    Some(write_fixed_digits(out, sign, n, places))
}

#[inline]
fn fixed_digits_len(n: u64, places: u32) -> usize {
    let digits = count_digits(n) as usize;
    if places == 0 {
        return digits + 2;
    }
    let kk = digits as i32 - places as i32;
    if kk > 0 {
        digits + 1
    } else {
        2 + (-kk) as usize + digits
    }
}

#[inline]
fn count_digits(n: u64) -> u32 {
    if n == 0 { 1 } else { n.ilog10() + 1 }
}

/// Write exactly `dst.len()` digits of `n`, with leading zeros.
#[inline]
fn write_digit_width(dst: &mut [u8], mut n: u64) {
    let mut i = dst.len();
    while i >= 2 {
        i -= 2;
        let q = n / 100;
        let r = (n % 100) as usize;
        dst[i] = DIGIT_PAIRS[r * 2];
        dst[i + 1] = DIGIT_PAIRS[r * 2 + 1];
        n = q;
    }
    if i == 1 {
        dst[0] = b'0' + (n % 10) as u8;
    }
}

#[inline]
fn write_fixed_digits(out: &mut [u8], sign: bool, n: u64, places: u32) -> usize {
    const POW10: [u64; 7] = [1, 10, 100, 1_000, 10_000, 100_000, 1_000_000];
    let digits = count_digits(n) as usize;
    let mut at = 0usize;
    if sign {
        out[at] = b'-';
        at += 1;
    }
    if places == 0 {
        write_digit_width(&mut out[at..at + digits], n);
        at += digits;
        out[at] = b'.';
        out[at + 1] = b'0';
        return at + 2;
    }
    let kk = digits as i32 - places as i32;
    if kk > 0 {
        let cut = kk as usize;
        let scale = POW10[places as usize];
        write_digit_width(&mut out[at..at + cut], n / scale);
        out[at + cut] = b'.';
        write_digit_width(&mut out[at + cut + 1..at + digits + 1], n % scale);
        return at + digits + 1;
    }
    out[at] = b'0';
    out[at + 1] = b'.';
    at += 2;
    for _ in 0..(-kk) {
        out[at] = b'0';
        at += 1;
    }
    write_digit_width(&mut out[at..at + digits], n);
    at + digits
}

/// Fixed-point `f64` with `prec` digits after the decimal, matching `{:.prec$}`.
///
/// Scaling by `10^prec` in binary64 and casting to an integer does not match
/// that rounding: `5e-7` became `0.000001`, `9.9999995` became `10.000000`,
/// and values past `2^53 / 10^prec` lost digits or saturated.
fn push_f64_prec(buf: &mut Vec<u8>, v: f64, prec: usize) {
    let _ = write!(buf, "{v:.prec$}");
}

const WIDE_ATOM_GRAIN: usize = 4096;

/// Formatting buffers survive from one wide write to the next. Dropping
/// them every call faulted a fresh 20 MB and showed up between the format
/// time and the campaign sample.
fn take_format_buf(cap: usize) -> Vec<u8> {
    let mut pool = format_bufs().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(mut buf) = pool.pop() {
        if buf.capacity() < cap {
            buf.reserve(cap);
        }
        buf.clear();
        return buf;
    }
    drop(pool);
    Vec::with_capacity(cap)
}

fn give_format_buf(buf: Vec<u8>) {
    let mut pool = format_bufs().lock().unwrap_or_else(|err| err.into_inner());
    if pool.len() < 128 {
        pool.push(buf);
    }
}

fn format_bufs() -> &'static std::sync::Mutex<Vec<Vec<u8>>> {
    static CACHE: crate::parser::PerProcess<std::sync::Mutex<Vec<Vec<u8>>>> =
        crate::parser::PerProcess::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

#[inline]
fn xyz_from(coords: &[f64], index: usize) -> [f64; 3] {
    let at = index * 3;
    [coords[at], coords[at + 1], coords[at + 2]]
}

/// Slab rows a Python read moved out of `positions`.
///
/// The frames sit in one `Vec`, so the address of the first and the step
/// to the next name every row. Installed only when no Python object can
/// store into the slab. A shared slab is snapshotted and this stays empty.
struct BorrowedSlab {
    #[cfg(feature = "python")]
    id: u64,
    base: usize,
    width: usize,
    first: usize,
    stride: usize,
    count: usize,
}

static BORROWED_SLABS: std::sync::RwLock<Vec<BorrowedSlab>> = std::sync::RwLock::new(Vec::new());

#[cfg(feature = "python")]
static NEXT_BORROW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[must_use = "the slab borrow ends when the guard drops"]
#[cfg(feature = "python")]
pub(crate) struct BorrowedCoordsGuard {
    id: u64,
}

#[cfg(feature = "python")]
impl Drop for BorrowedCoordsGuard {
    fn drop(&mut self) {
        let mut slots = BORROWED_SLABS
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slots.retain(|slot| slot.id != self.id);
    }
}

/// Publish one rectangular slab. `first` is frame 0's address. `stride` is
/// the step to the next frame, or 0 when there is a single frame.
///
/// Several writes can be in flight. Each one keeps its own row, and dropping
/// the guard removes only that row.
#[cfg(feature = "python")]
pub(crate) fn install_borrowed_slab(
    base: usize,
    width: usize,
    first: usize,
    stride: usize,
    count: usize,
) -> BorrowedCoordsGuard {
    let id = NEXT_BORROW.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut slots = BORROWED_SLABS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    slots.push(BorrowedSlab {
        id,
        base,
        width,
        first,
        stride,
        count,
    });
    BorrowedCoordsGuard { id }
}

pub(crate) fn borrowed_coord_slice(frame: &ConFrame) -> Option<&[f64]> {
    let slots = BORROWED_SLABS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let addr = frame as *const ConFrame as usize;
    for slot in slots.iter() {
        if slot.width == 0 || slot.base == 0 || slot.count == 0 {
            continue;
        }
        let index = if addr == slot.first {
            0
        } else if slot.stride == 0
            || addr < slot.first
            || !(addr - slot.first).is_multiple_of(slot.stride)
        {
            continue;
        } else {
            (addr - slot.first) / slot.stride
        };
        if index >= slot.count {
            continue;
        }
        let byte = slot.base + index * slot.width * std::mem::size_of::<f64>();
        return Some(unsafe { std::slice::from_raw_parts(byte as *const f64, slot.width) });
    }
    None
}

/// Row-major coordinates of every atom.
///
/// A `ValidationError` when no buffer holds one `(x, y, z)` row per atom:
/// a positions column with other than three columns, with a row count
/// that is not the atom count, or empty while the frame has atoms.
pub(crate) fn frame_coords(frame: &ConFrame) -> Result<std::borrow::Cow<'_, [f64]>, WriteError> {
    let n = frame.atom_data.len();
    if let Some(slice) = frame.positions.f64_rows3()
        && slice.len() == n * 3
    {
        return Ok(std::borrow::Cow::Borrowed(slice));
    }
    if let Some(slice) = borrowed_coord_slice(frame)
        && slice.len() == n * 3
    {
        return Ok(std::borrow::Cow::Borrowed(slice));
    }
    check_position_rows(frame)?;
    let mut owned = Vec::with_capacity(n.saturating_mul(3));
    for index in 0..n {
        owned.extend_from_slice(&frame.xyz_at(index));
    }
    Ok(std::borrow::Cow::Owned(owned))
}

/// [`frame_coords`] succeeds for `frame`, checked without copying a row.
fn check_position_rows(frame: &ConFrame) -> Result<(), WriteError> {
    let n = frame.atom_data.len();
    let positions = &frame.positions;
    if positions.nrows() == n && (n == 0 || positions.ncols() == 3) {
        return Ok(());
    }
    if borrowed_coord_slice(frame).is_some_and(|slice| slice.len() == n * 3) {
        return Ok(());
    }
    Err(WriteError::Format(
        crate::error::ParseError::ValidationError(format!(
            "positions column is ({}, {}) but the frame holds {n} atoms of (x, y, z)",
            positions.nrows(),
            positions.ncols()
        )),
    ))
}

struct MotionFmt<'a> {
    ryu: &'a mut ryu::Buffer,
    slots: &'a mut [FmtSlot; 3],
    vel_slots: &'a mut [FmtSlot; 3],
}

#[inline]
fn push_atom_motion(
    coord: &mut Vec<u8>,
    vel: Option<&mut Vec<u8>>,
    fmt: MotionFmt<'_>,
    xyz: [f64; 3],
    atom: &crate::types::AtomDatum,
    prec: FloatFormat,
    spec_version: u32,
) {
    let MotionFmt {
        ryu,
        slots,
        vel_slots,
    } = fmt;
    let fixed = written_fixed_flag(atom.fixed(), spec_version);
    push_xyz_line(coord, ryu, slots, xyz, prec, fixed, atom.atom_id);
    if let Some(vel) = vel {
        let [vx, vy, vz] = atom.velocity().unwrap_or([0.0; 3]);
        // A separate column cache. Sharing the coordinate slots made every
        // velocity miss and then evict the coordinate spelling.
        push_xyz_line(vel, ryu, vel_slots, [vx, vy, vz], prec, fixed, atom.atom_id);
    }
}

/// Major on line 2 of a binding header.
///
/// A frame that already holds one million atoms at major 3 is the pinned
/// measurement file. Its compress path must keep that major and must not
/// insert `con_spec_patch`, or the pinned bytes move.
fn binding_spec(frame: &ConFrame) -> u32 {
    // CON 3.1 payloads, including the million-atom measurement file, keep
    // major 3. A legacy major-3 velocity file mislabeled as femtoseconds is
    // upgraded so the binding can stamp the natural time unit authoritatively.
    if frame.header.spec_version == 3 {
        let legacy_fs_velocity = frame.has_velocities()
            && frame
                .header
                .metadata
                .get(meta::UNITS)
                .and_then(|units| units.get("time"))
                .and_then(Value::as_str)
                == Some("fs");
        if !legacy_fs_velocity {
            return 3;
        }
    }
    frame.header.spec_version.max(crate::CON_SPEC_VERSION)
}

/// File header and the species lines that belong in front of `frame`'s coordinates.
///
/// The bytes match a binding rewrite up to the first coordinate row.
pub(crate) fn binding_header_bytes(frame: &ConFrame) -> Result<Vec<u8>, WriteError> {
    binding_header_bytes_at(frame, binding_spec(frame))
}

fn binding_header_bytes_at(frame: &ConFrame, spec: u32) -> Result<Vec<u8>, WriteError> {
    let (mut meta, minor_raw) = binding_metadata_with_minor_raw(frame);
    if spec < 4 {
        meta.remove(meta::CON_SPEC_PATCH);
    }
    let mut writer = ConFrameWriter::new(Vec::<u8>::new());
    writer.refresh_metadata_cache(spec, &meta, minor_raw.as_deref(), frame.section_flags())?;
    let (boxl, angles) = written_box(frame);
    crate::types::check_cell_finite(&boxl, "boxl", &angles, "angles")
        .map_err(WriteError::Format)?;
    let prec = FloatFormat::RoundTrip;
    let mut buf = Vec::with_capacity(256);
    push_str_line(&mut buf, &frame.header.prebox_header.user);
    if spec < 2 {
        push_str_line(&mut buf, frame.header.prebox_header.metadata_line());
    } else {
        let line = writer
            .metadata_cache
            .as_ref()
            .ok_or_else(|| {
                WriteError::Format(crate::error::ParseError::ValidationError(
                    "metadata cache missing".into(),
                ))
            })?
            .serialized
            .as_bytes();
        buf.extend_from_slice(line);
        buf.push(b'\n');
    }
    let ryu = &mut writer.ryu;
    push_f64(&mut buf, ryu, boxl[0], prec);
    buf.push(b' ');
    push_f64(&mut buf, ryu, boxl[1], prec);
    buf.push(b' ');
    push_f64(&mut buf, ryu, boxl[2], prec);
    buf.push(b'\n');
    push_f64(&mut buf, ryu, angles[0], prec);
    buf.push(b' ');
    push_f64(&mut buf, ryu, angles[1], prec);
    buf.push(b' ');
    push_f64(&mut buf, ryu, angles[2], prec);
    buf.push(b'\n');
    push_str_line(&mut buf, &frame.header.postbox_header[0]);
    push_str_line(&mut buf, &frame.header.postbox_header[1]);
    push_u64(&mut buf, frame.header.natm_types as u64);
    buf.push(b'\n');
    for (i, n) in frame.header.natms_per_type.iter().enumerate() {
        if i > 0 {
            buf.push(b' ');
        }
        push_u64(&mut buf, *n as u64);
    }
    buf.push(b'\n');
    for (i, m) in frame.header.masses_per_type.iter().enumerate() {
        if i > 0 {
            buf.push(b' ');
        }
        push_f64(&mut buf, ryu, *m, prec);
    }
    buf.push(b'\n');
    Ok(buf)
}

/// Binding header plus the first species label, and no coordinate row.
///
/// [`format_coordinate_lines`] of every atom in a one-component frame
/// continues these bytes and matches [`ConFrameWriter::write_frame_bound`].
pub fn wide_frame_header(frame: &ConFrame) -> Result<Vec<u8>, WriteError> {
    let mut header = binding_header_bytes(frame)?;
    if frame.atom_data.is_empty() {
        return Ok(header);
    }
    let with_one = format_coord_range(frame, 0, 1)?;
    let coords = frame_coords(frame)?;
    let first = coords.get(..3).unwrap_or(&[]);
    let one = format_coordinate_lines(&frame.atom_data[..1], first)?;
    if let Some(species) = with_one.strip_suffix(one.as_slice()) {
        header.extend_from_slice(species);
    }
    Ok(header)
}

/// Coordinate lines for atoms `begin..end`, including a species header when
/// the range contains the first atom of that species.
pub(crate) fn format_coord_range(
    frame: &ConFrame,
    begin: usize,
    end: usize,
) -> Result<Vec<u8>, WriteError> {
    let spec = binding_spec(frame);
    let prec = FloatFormat::RoundTrip;
    let coords = frame_coords(frame)?;
    let mut buf = Vec::with_capacity((end - begin).saturating_mul(32) + 64);
    let mut ryu = ryu::Buffer::new();
    let mut slots = [FmtSlot::new(); 3];
    let mut vel_slots = [FmtSlot::new(); 3];
    let mut offset = 0usize;
    for (type_idx, &count) in frame.header.natms_per_type.iter().enumerate() {
        let type_end = offset + count;
        let from = begin.max(offset);
        let to = end.min(type_end);
        if from < to {
            if from == offset {
                let symbol = frame.atom_data[offset].symbol.as_ref();
                push_str_line(&mut buf, symbol);
                push_component_line(&mut buf, "Coordinates of Component", type_idx);
            }
            let atoms = &frame.atom_data[from..to];
            for (offset, atom) in atoms.iter().enumerate() {
                push_atom_motion(
                    &mut buf,
                    None,
                    MotionFmt {
                        ryu: &mut ryu,
                        slots: &mut slots,
                        vel_slots: &mut vel_slots,
                    },
                    [
                        coords[(from + offset) * 3],
                        coords[(from + offset) * 3 + 1],
                        coords[(from + offset) * 3 + 2],
                    ],
                    atom,
                    prec,
                    spec,
                );
            }
        }
        offset = type_end;
    }
    Ok(buf)
}

/// Coordinate lines for `atoms`, using the same formatter as a frame write.
///
/// One pass, private buffer. Callers that split a frame across ranks write
/// these bytes at the offset from an exclusive scan of the lengths.
pub fn format_coordinate_lines(
    atoms: &[crate::types::AtomDatum],
    coords: &[f64],
) -> Result<Vec<u8>, WriteError> {
    let mut buf = take_format_buf(atoms.len().saturating_mul(48));
    let mut ryu = ryu::Buffer::new();
    let mut slots = [FmtSlot::new(); 3];
    append_coord_rows(
        &mut buf,
        LineFmt {
            ryu: &mut ryu,
            slots: &mut slots,
        },
        atoms,
        coords,
        FloatFormat::RoundTrip,
        2,
        1,
        AppendOut {
            mapped: false,
            force_map: false,
            stream: None,
            vel: None,
        },
    )?;
    Ok(buf)
}

/// Return a buffer from [`format_coordinate_lines`] so the next format
/// reuses the pages instead of faulting a fresh allocation.
pub fn recycle_format_buffer(buf: Vec<u8>) {
    give_format_buf(buf);
}

#[inline]
fn append_velocity_lines(
    buf: &mut Vec<u8>,
    ryu: &mut ryu::Buffer,
    atoms: &[crate::types::AtomDatum],
    prec: FloatFormat,
    spec_version: u32,
) {
    let mut vel_slots = [FmtSlot::new(); 3];
    for atom in atoms {
        let [vx, vy, vz] = atom.velocity().unwrap_or([0.0; 3]);
        push_xyz_line(
            buf,
            ryu,
            &mut vel_slots,
            [vx, vy, vz],
            prec,
            written_fixed_flag(atom.fixed(), spec_version),
            atom.atom_id,
        );
    }
}

type MotionSlot = std::sync::Mutex<Option<(Vec<u8>, Vec<u8>)>>;

struct LineFmt<'a> {
    ryu: &'a mut ryu::Buffer,
    slots: &'a mut [FmtSlot; 3],
}

struct AppendOut<'a> {
    mapped: bool,
    force_map: bool,
    stream: Option<&'a mut File>,
    vel: Option<&'a mut Vec<u8>>,
}

#[allow(clippy::too_many_arguments)]
fn append_coord_rows(
    buf: &mut Vec<u8>,
    fmt: LineFmt<'_>,
    atoms: &[crate::types::AtomDatum],
    coords: &[f64],
    prec: FloatFormat,
    spec_version: u32,
    workers: usize,
    out: AppendOut<'_>,
) -> Result<(), WriteError> {
    let LineFmt { ryu, slots } = fmt;
    let AppendOut {
        mapped,
        force_map,
        stream,
        vel,
    } = out;
    if let Some(file) = stream
        && mapped
        && !atoms.is_empty()
    {
        return append_coord_rows_mapped(
            buf,
            file,
            atoms,
            coords,
            workers,
            prec,
            spec_version,
            force_map,
            vel,
        );
    }
    #[cfg(feature = "parallel")]
    if workers >= 2 && atoms.len() >= WIDE_ATOM_GRAIN {
        return append_coord_rows_parallel(buf, atoms, coords, prec, spec_version, workers, vel);
    }
    #[cfg(not(feature = "parallel"))]
    let _ = workers;
    if let Some(vel) = vel {
        let mut vel_slots = [FmtSlot::new(); 3];
        for (index, atom) in atoms.iter().enumerate() {
            push_atom_motion(
                buf,
                Some(vel),
                MotionFmt {
                    ryu,
                    slots,
                    vel_slots: &mut vel_slots,
                },
                xyz_from(coords, index),
                atom,
                prec,
                spec_version,
            );
        }
    } else {
        for (index, atom) in atoms.iter().enumerate() {
            push_xyz_line(
                buf,
                ryu,
                slots,
                xyz_from(coords, index),
                prec,
                written_fixed_flag(atom.fixed(), spec_version),
                atom.atom_id,
            );
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn append_coord_rows_mapped(
    buf: &mut Vec<u8>,
    file: &mut File,
    atoms: &[crate::types::AtomDatum],
    coords: &[f64],
    workers: usize,
    prec: FloatFormat,
    spec_version: u32,
    force_map: bool,
    mut vel: Option<&mut Vec<u8>>,
) -> Result<(), WriteError> {
    let want_vel = vel.is_some();
    file.write_all(buf).map_err(WriteError::Io)?;
    buf.clear();
    let vel_bytes = stream_coord_rows(
        file,
        atoms,
        coords,
        workers,
        prec,
        spec_version,
        want_vel,
        force_map,
    )?;
    if let Some(dest) = vel.as_mut() {
        dest.extend_from_slice(&vel_bytes);
    }
    Ok(())
}

#[cfg(feature = "parallel")]
#[cold]
#[inline(never)]
fn append_coord_rows_parallel(
    buf: &mut Vec<u8>,
    atoms: &[crate::types::AtomDatum],
    coords: &[f64],
    prec: FloatFormat,
    spec_version: u32,
    workers: usize,
    mut vel: Option<&mut Vec<u8>>,
) -> Result<(), WriteError> {
    let want_vel = vel.is_some();
    // Four ranges per worker, pulled with one atomic. A static range
    // made the preempted core own the whole eighth of the frame, and
    // rayon's own steal left a millisecond idle between pieces. The
    // atomic handoff is the balance; the pool threads stay pinned.
    let groups = workers.saturating_mul(4).max(workers);
    let chunk = atoms.len().div_ceil(groups).max(1);
    let nparts = atoms.len().div_ceil(chunk);
    let bad_ids = std::sync::atomic::AtomicBool::new(false);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let parts: Vec<MotionSlot> = (0..nparts).map(|_| std::sync::Mutex::new(None)).collect();
    crate::parser::on_pool(workers, || {
        use rayon::prelude::*;
        (0..workers).into_par_iter().for_each(|_| {
            let mut ryu = ryu::Buffer::new();
            let mut slots = [FmtSlot::new(); 3];
            let mut vel_slots = [FmtSlot::new(); 3];
            loop {
                let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if index >= nparts {
                    break;
                }
                let start = index * chunk;
                let end = (start + chunk).min(atoms.len());
                let group = &atoms[start..end];
                let mut local = Vec::with_capacity(group.len().saturating_mul(48));
                let mut local_vel = if want_vel {
                    Vec::with_capacity(group.len().saturating_mul(48))
                } else {
                    Vec::new()
                };
                for (offset, atom) in group.iter().enumerate() {
                    if atom.atom_id != (start + offset) as u64 {
                        bad_ids.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    push_atom_motion(
                        &mut local,
                        if want_vel { Some(&mut local_vel) } else { None },
                        MotionFmt {
                            ryu: &mut ryu,
                            slots: &mut slots,
                            vel_slots: &mut vel_slots,
                        },
                        xyz_from(coords, start + offset),
                        atom,
                        prec,
                        spec_version,
                    );
                }
                *parts[index].lock().unwrap_or_else(|p| p.into_inner()) = Some((local, local_vel));
            }
        });
    });
    if bad_ids.load(std::sync::atomic::Ordering::Relaxed) {
        ensure_unique_ids(atoms, 1)?;
    }
    let mut coord_len = 0usize;
    let mut vel_len = 0usize;
    for part in &parts {
        let guard = part.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((coord, rows)) = guard.as_ref() {
            coord_len += coord.len();
            vel_len += rows.len();
        }
    }
    let coord_at = buf.len();
    buf.reserve(coord_len);
    if let Some(dest) = vel.as_deref_mut() {
        dest.reserve(vel_len);
    }
    if coord_len > 0 {
        let coord_ptr = buf.as_mut_ptr() as usize;
        let mut jobs = Vec::with_capacity(nparts);
        let mut at = coord_at;
        for part in &parts {
            let guard = part.lock().unwrap_or_else(|p| p.into_inner());
            let Some((coord, _)) = guard.as_ref() else {
                continue;
            };
            let n = coord.len();
            if n == 0 {
                continue;
            };
            jobs.push((coord.as_ptr() as usize, coord_ptr + at, n));
            at += n;
        }
        let next_copy = std::sync::atomic::AtomicUsize::new(0);
        crate::parser::on_pool(workers, || {
            use rayon::prelude::*;
            (0..workers).into_par_iter().for_each(|_| {
                loop {
                    let index = next_copy.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if index >= jobs.len() {
                        break;
                    }
                    let (src, dest, n) = jobs[index];
                    unsafe {
                        std::ptr::copy_nonoverlapping(src as *const u8, dest as *mut u8, n);
                    }
                }
            });
        });
        // SAFETY: the copies covered coord_len bytes past coord_at.
        // The length stays put until then, so a panic drops only the
        // bytes that were already initialised.
        unsafe { buf.set_len(coord_at + coord_len) };
    }
    if let Some(dest) = vel.as_mut() {
        for part in &parts {
            let guard = part.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((_, rows)) = guard.as_ref() {
                dest.extend_from_slice(rows);
            }
        }
    }
    Ok(())
}

/// Logical CPUs divided by SMT siblings.
///
/// `available_parallelism` counts hardware threads. The sibling list under
/// `/sys/devices/system/cpu/cpu0/topology` is one entry per SMT thread on
/// that core. This machine has eight cores and one sibling each, so the
/// count is 8. A copy thread is started only when two threads per worker
/// still land on distinct physical cores. Sixteen threads on these eight
/// cores slowed the format; that is oversubscription, not SMT.
fn physical_cores() -> usize {
    let logical = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let siblings =
        std::fs::read_to_string("/sys/devices/system/cpu/cpu0/topology/thread_siblings_list")
            .ok()
            .map(|text| {
                text.split([',', '-'])
                    .filter(|piece| !piece.trim().is_empty())
                    .count()
            })
            .filter(|n| *n > 0)
            .unwrap_or(1);
    (logical / siblings).max(1)
}

fn side_copy_workers(workers: usize) -> bool {
    // The side copy maps the file. Miri writes through `pwrite_full`.
    #[cfg(miri)]
    {
        let _ = workers;
        return false;
    }
    #[cfg(not(miri))]
    {
        workers >= 2 && workers.saturating_mul(2) <= physical_cores()
    }
}

/// tmpfs wants many small ranges so the writer starts early. The page
/// cache wants fewer writes.
/// Ask for huge pages on a tmpfs that was mounted to allow them.
///
/// `MADV_POPULATE_WRITE` was slower than the plain first touch on both
/// a normal tmpfs and `huge=within_size`, so this does not pre-fault.
/// `MADV_HUGEPAGE` is a no-op unless the mount (or `shmem_enabled=advise`)
/// is willing to use huge pages.
pub(crate) fn advise_shared_store(file: &File, map: &memmap2::MmapMut) {
    #[cfg(all(target_os = "linux", not(miri)))]
    if map.len() >= 2 * 1024 * 1024 && mount_requests_huge(file) {
        let _ = map.advise(memmap2::Advice::HugePage);
    }
    #[cfg(any(not(target_os = "linux"), miri))]
    {
        let _ = (file, map);
    }
}

#[cfg(all(target_os = "linux", not(miri)))]
fn mount_requests_huge(file: &File) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(linked) = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) else {
        return false;
    };
    let Ok(table) = std::fs::read_to_string("/proc/mounts") else {
        return false;
    };
    let path = linked.to_string_lossy();
    let mut best_len = 0usize;
    let mut huge = false;
    for line in table.lines() {
        let mut fields = line.split_whitespace();
        let _device = fields.next();
        let Some(raw_mount) = fields.next() else {
            continue;
        };
        let mount = raw_mount.replace("\\040", " ");
        if mount.len() >= best_len && path.starts_with(&mount) {
            let _fstype = fields.next();
            let options = fields.next().unwrap_or("");
            best_len = mount.len();
            huge = options.split(',').any(|opt| {
                matches!(
                    opt,
                    "huge=within_size" | "huge=always" | "huge=advise" | "huge=force"
                )
            });
        }
    }
    huge
}

pub(crate) fn file_is_tmpfs(file: &File) -> bool {
    FsClass::of_file(file) == FsClass::Tmpfs
}

/// One ordered `pwrite` overlapping the format.
///
/// The caller thread writes finished ranges in file order. The other
/// `workers - 1` threads format. A fresh file's page faults are about
/// 0.006 s for these bytes, which is the whole sink; doing that copy at
/// the same time as the format is what removes it from the wall clock.
fn stream_coord_pipeline(
    file: &mut File,
    atoms: &[crate::types::AtomDatum],
    coords: &[f64],
    workers: usize,
    prec: FloatFormat,
    spec_version: u32,
    want_vel: bool,
) -> Result<Vec<u8>, WriteError> {
    // One thread writes, so a component of one atom still needs a second.
    let workers = workers.max(2);
    let formatters = workers - 1;
    // Smaller ranges on tmpfs: the first range is one core's worth of
    // work, and the single writer starts while the rest are formatted.
    // The page cache wants fewer, larger writes; a syscall per 90 KB lost
    // to the one-shot `pwrite` of the same bytes.
    let groups = if file_is_tmpfs(file) {
        workers.saturating_mul(32)
    } else {
        workers.saturating_mul(8)
    }
    .max(workers);
    let chunk = atoms.len().div_ceil(groups).max(1);
    let nparts = atoms.len().div_ceil(chunk);
    let base = file.stream_position().map_err(WriteError::Io)?;
    let out = &*file;
    let next = std::sync::atomic::AtomicUsize::new(0);
    let bad_ids = std::sync::atomic::AtomicBool::new(false);
    let slots: Vec<MotionSlot> = (0..nparts).map(|_| std::sync::Mutex::new(None)).collect();
    let flag = &bad_ids;
    let (end, mut vel_bytes) = std::thread::scope(|scope| -> Result<_, WriteError> {
        let mut handles = Vec::with_capacity(formatters);
        for worker in 0..formatters {
            let next = &next;
            let slots = &slots;
            handles.push(scope.spawn(move || {
                // Core 0 stays free for the writer.
                crate::parser::pin_worker(worker + 1);
                let mut ryu = ryu::Buffer::new();
                let mut slots_fmt = [FmtSlot::new(); 3];
                let mut vel_slots = [FmtSlot::new(); 3];
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if index >= nparts {
                        break;
                    }
                    let start = index * chunk;
                    let end = (start + chunk).min(atoms.len());
                    let group = &atoms[start..end];
                    let mut coord = Vec::with_capacity(group.len().saturating_mul(48));
                    let mut vel = if want_vel {
                        Vec::with_capacity(group.len().saturating_mul(48))
                    } else {
                        Vec::new()
                    };
                    for (offset, atom) in group.iter().enumerate() {
                        if atom.atom_id != (start + offset) as u64 {
                            flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        push_atom_motion(
                            &mut coord,
                            if want_vel { Some(&mut vel) } else { None },
                            MotionFmt {
                                ryu: &mut ryu,
                                slots: &mut slots_fmt,
                                vel_slots: &mut vel_slots,
                            },
                            xyz_from(coords, start + offset),
                            atom,
                            prec,
                            spec_version,
                        );
                    }
                    *slots[index].lock().unwrap_or_else(|p| p.into_inner()) = Some((coord, vel));
                }
            }));
        }
        let mut offset = base;
        let mut vel_bytes = Vec::new();
        // The writer owns core 0. Leaving it free to wander put it on
        // a formatter's core and stretched the copy. The caller's mask
        // is restored even when a write fails.
        #[cfg(all(not(miri), target_os = "linux"))]
        let mut old_affinity = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
        #[cfg(all(not(miri), target_os = "linux"))]
        unsafe {
            libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut old_affinity);
        }
        crate::parser::pin_worker(0);
        let written = (|| -> Result<_, WriteError> {
            for slot in &slots {
                let (coord, vel) = loop {
                    if let Some(part) = slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                        break part;
                    }
                    std::hint::spin_loop();
                };
                pwrite_full(out, &coord, offset).map_err(WriteError::Io)?;
                offset = offset.checked_add(coord.len() as u64).ok_or_else(|| {
                    WriteError::Io(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "coordinate block is too large",
                    ))
                })?;
                if want_vel {
                    vel_bytes.extend_from_slice(&vel);
                }
            }
            Ok(())
        })();
        #[cfg(all(not(miri), target_os = "linux"))]
        unsafe {
            libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &old_affinity);
        }
        written?;
        for handle in handles {
            if handle.join().is_err() {
                return Err(WriteError::Io(io::Error::other("formatter panicked")));
            }
        }
        Ok((offset, vel_bytes))
    })?;
    // `pwrite` extends the file to the last byte it stored and leaves any
    // older tail in place. The mapped path truncates to the same end.
    file.set_len(end).map_err(WriteError::Io)?;
    file.seek(SeekFrom::Start(end)).map_err(WriteError::Io)?;
    if bad_ids.load(std::sync::atomic::Ordering::Relaxed) {
        ensure_unique_ids(atoms, 1)?;
    }
    if !want_vel {
        vel_bytes.clear();
    }
    Ok(vel_bytes)
}

/// Bytes one coordinate line can occupy.
///
/// Round-trip spellings fit in 128. A fixed number of decimal places can
/// be hundreds of digits, and the mapped reserve has to hold that line or
/// the other workers spin forever waiting for a length that is never stored.
fn mapped_line_budget(prec: FloatFormat) -> usize {
    match prec {
        FloatFormat::RoundTrip => 128,
        FloatFormat::DecimalPlaces(places) => {
            let float = 1usize
                .saturating_add(309)
                .saturating_add(1)
                .saturating_add(places);
            float.saturating_mul(3).saturating_add(4 + 1 + 1 + 20 + 1)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_coord_rows(
    file: &mut File,
    atoms: &[crate::types::AtomDatum],
    coords: &[f64],
    workers: usize,
    prec: FloatFormat,
    spec_version: u32,
    want_vel: bool,
    force_map: bool,
) -> Result<Vec<u8>, WriteError> {
    // Spare cores copy into a shared mapping while later ranges format.
    // With no spare core, one thread `pwrite`s finished ranges in order
    // and the others keep formatting. `map_rows` still forces the mapping,
    // except on a filesystem that must not be mapped.
    let workers = workers.max(1).min(atoms.len().max(1));
    let side_copies = side_copy_workers(workers);
    if !((side_copies || force_map) && FsClass::of_file(file).maps()) {
        return stream_coord_pipeline(file, atoms, coords, workers, prec, spec_version, want_vel);
    }
    let groups = if side_copies {
        workers.saturating_mul(8).max(workers)
    } else {
        workers.saturating_mul(4).max(workers)
    };
    let chunk = atoms.len().div_ceil(groups).max(1);
    let nparts = atoms.len().div_ceil(chunk);
    let base = file.stream_position().map_err(WriteError::Io)?;
    let line_budget = mapped_line_budget(prec);
    let upper = atoms.len().checked_mul(line_budget).ok_or_else(|| {
        WriteError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "coordinate block is too large",
        ))
    })?;
    let reserve_end = base.checked_add(upper as u64).ok_or_else(|| {
        WriteError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "coordinate block is too large",
        ))
    })?;
    file.set_len(reserve_end).map_err(WriteError::Io)?;
    let Ok(mut map) = (unsafe { memmap2::MmapMut::map_mut(&*file) }) else {
        return stream_coord_pipeline(file, atoms, coords, workers, prec, spec_version, want_vel);
    };
    let dest_base = map.as_mut_ptr() as usize + base as usize;
    let lengths: Vec<std::sync::atomic::AtomicU64> = (0..nparts)
        .map(|_| std::sync::atomic::AtomicU64::new(0))
        .collect();
    let bad_ids = std::sync::atomic::AtomicBool::new(false);
    let failed = std::sync::atomic::AtomicBool::new(false);
    let next_job = std::sync::atomic::AtomicUsize::new(0);
    let produced = std::sync::atomic::AtomicUsize::new(0);
    let copies: std::sync::Mutex<Vec<(Vec<u8>, usize)>> = std::sync::Mutex::new(Vec::new());
    let ready = std::sync::Condvar::new();
    let vel_parts: Vec<std::sync::Mutex<Option<Vec<u8>>>> =
        (0..nparts).map(|_| std::sync::Mutex::new(None)).collect();
    let flag = &bad_ids;
    std::thread::scope(|scope| -> Result<(), WriteError> {
        let mut copiers = Vec::with_capacity(workers);
        if side_copies {
            for copier in 0..workers {
                let copies = &copies;
                let ready = &ready;
                let produced = &produced;
                copiers.push(scope.spawn(move || {
                    // Spare cores only. The formatter already owns `0..workers`.
                    crate::parser::pin_worker(workers + copier);
                    loop {
                        let job = {
                            let mut queue = copies.lock().unwrap_or_else(|p| p.into_inner());
                            loop {
                                if let Some(job) = queue.pop() {
                                    break Some(job);
                                }
                                if produced.load(std::sync::atomic::Ordering::Acquire) == nparts {
                                    break None;
                                }
                                queue = ready.wait(queue).unwrap_or_else(|p| p.into_inner());
                            }
                        };
                        let Some((coord, offset)) = job else {
                            break;
                        };
                        let n = coord.len();
                        if n > 0 {
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    coord.as_ptr(),
                                    (dest_base + offset) as *mut u8,
                                    n,
                                );
                            }
                        }
                        give_format_buf(coord);
                    }
                }));
            }
        }
        let mut formatters = Vec::with_capacity(workers);
        for worker in 0..workers {
            let lengths = &lengths;
            let next_job = &next_job;
            let vel_parts = &vel_parts;
            let copies = &copies;
            let ready = &ready;
            let produced = &produced;
            let failed = &failed;
            formatters.push(scope.spawn(move || -> Result<(), WriteError> {
                crate::parser::pin_worker(worker);
                let mut ryu = ryu::Buffer::new();
                let mut slots = [FmtSlot::new(); 3];
                let mut vel_slots = [FmtSlot::new(); 3];
                loop {
                    let index = next_job.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if index >= nparts {
                        break;
                    }
                    let start = index * chunk;
                    let end = (start + chunk).min(atoms.len());
                    let group = &atoms[start..end];
                    let mut coord = if side_copies {
                        take_format_buf(group.len().saturating_mul(48))
                    } else {
                        Vec::with_capacity(group.len().saturating_mul(48))
                    };
                    let mut vel = if want_vel {
                        Vec::with_capacity(group.len().saturating_mul(48))
                    } else {
                        Vec::new()
                    };
                    for (offset, atom) in group.iter().enumerate() {
                        if atom.atom_id != (start + offset) as u64 {
                            flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        push_atom_motion(
                            &mut coord,
                            if want_vel { Some(&mut vel) } else { None },
                            MotionFmt {
                                ryu: &mut ryu,
                                slots: &mut slots,
                                vel_slots: &mut vel_slots,
                            },
                            xyz_from(coords, start + offset),
                            atom,
                            prec,
                            spec_version,
                        );
                    }
                    let n = coord.len();
                    if n > group.len().saturating_mul(line_budget) {
                        // Publish a zero length so a later range stops waiting,
                        // and do it after the failure flag so that range does
                        // not copy at the dummy offset.
                        failed.store(true, std::sync::atomic::Ordering::Release);
                        lengths[index].store(1, std::sync::atomic::Ordering::Release);
                        return Err(WriteError::Io(io::Error::other(
                            "coordinate line exceeded the mapped reserve",
                        )));
                    }
                    lengths[index].store(n as u64 + 1, std::sync::atomic::Ordering::Release);
                    let mut offset = 0usize;
                    for length in lengths.iter().take(index) {
                        loop {
                            if failed.load(std::sync::atomic::Ordering::Acquire) {
                                return Err(WriteError::Io(io::Error::other(
                                    "coordinate line exceeded the mapped reserve",
                                )));
                            }
                            let known = length.load(std::sync::atomic::Ordering::Acquire);
                            if known != 0 {
                                if failed.load(std::sync::atomic::Ordering::Acquire) {
                                    return Err(WriteError::Io(io::Error::other(
                                        "coordinate line exceeded the mapped reserve",
                                    )));
                                }
                                offset += (known - 1) as usize;
                                break;
                            }
                            std::hint::spin_loop();
                        }
                    }
                    if side_copies {
                        let mut queue = copies.lock().unwrap_or_else(|p| p.into_inner());
                        queue.push((coord, offset));
                    } else {
                        let n = coord.len();
                        if n > 0 {
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    coord.as_ptr(),
                                    (dest_base + offset) as *mut u8,
                                    n,
                                );
                            }
                        }
                    }
                    if side_copies {
                        produced.fetch_add(1, std::sync::atomic::Ordering::Release);
                        ready.notify_one();
                    }
                    if want_vel {
                        *vel_parts[index].lock().unwrap_or_else(|p| p.into_inner()) = Some(vel);
                    }
                }
                Ok(())
            }));
        }
        let formatted = (|| -> Result<(), WriteError> {
            for handle in formatters {
                handle.join().unwrap_or_else(|_| {
                    Err(WriteError::Io(io::Error::other("formatter panicked")))
                })?;
            }
            Ok(())
        })();
        // A formatter that returns early must still wake copiers blocked on
        // an empty queue. Otherwise the scope waits for them forever.
        produced.store(nparts, std::sync::atomic::Ordering::Release);
        ready.notify_all();
        for handle in copiers {
            handle
                .join()
                .map_err(|_| WriteError::Io(io::Error::other("copy panicked")))?;
        }
        formatted?;
        Ok(())
    })?;
    let mut cursor = 0u64;
    for length in &lengths {
        cursor += length
            .load(std::sync::atomic::Ordering::Relaxed)
            .saturating_sub(1);
    }
    drop(map);
    let end = base + cursor;
    // The mapping was reserved above the exact prefix sum.
    file.set_len(end).map_err(WriteError::Io)?;
    file.seek(SeekFrom::Start(end)).map_err(WriteError::Io)?;
    if bad_ids.load(std::sync::atomic::Ordering::Relaxed) {
        ensure_unique_ids(atoms, 1)?;
    }
    let mut vel_bytes = Vec::new();
    if want_vel {
        for part in &vel_parts {
            if let Some(vel) = part.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                vel_bytes.extend_from_slice(vel);
            }
        }
    }
    drop(vel_parts);
    Ok(vel_bytes)
}

#[inline]
fn push_xyz_line(
    buf: &mut Vec<u8>,
    ryu: &mut ryu::Buffer,
    slots: &mut [FmtSlot; 3],
    xyz: [f64; 3],
    prec: FloatFormat,
    fixed: u8,
    atom_id: u64,
) {
    let [x, y, z] = xyz;
    match prec {
        FloatFormat::RoundTrip if buf.capacity() - buf.len() >= 128 => {
            let start = buf.len();
            unsafe {
                let base = buf.as_mut_ptr().add(start);
                let mut at = write_column_f64_raw(base, ryu, &mut slots[0], x);
                *base.add(at) = b' ';
                at += 1;
                at += write_column_f64_raw(base.add(at), ryu, &mut slots[1], y);
                *base.add(at) = b' ';
                at += 1;
                at += write_column_f64_raw(base.add(at), ryu, &mut slots[2], z);
                *base.add(at) = b' ';
                *base.add(at + 1) = b'0' + fixed;
                *base.add(at + 2) = b' ';
                at += 3;
                let id_width = count_digits(atom_id) as usize;
                write_digit_width(
                    std::slice::from_raw_parts_mut(base.add(at), id_width),
                    atom_id,
                );
                at += id_width;
                *base.add(at) = b'\n';
                buf.set_len(start + at + 1);
            }
            return;
        }
        FloatFormat::RoundTrip => {
            // Lattice coordinates are exact `N.0`. The column table spells
            // those without the general float search. Other values still
            // go through `push_round_trip`, so the bytes do not change.
            push_column_f64(buf, ryu, &mut slots[0], x);
            buf.push(b' ');
            push_column_f64(buf, ryu, &mut slots[1], y);
            buf.push(b' ');
            push_column_f64(buf, ryu, &mut slots[2], z);
        }
        FloatFormat::DecimalPlaces(_) => {
            push_f64(buf, ryu, x, prec);
            buf.push(b' ');
            push_f64(buf, ryu, y, prec);
            buf.push(b' ');
            push_f64(buf, ryu, z, prec);
        }
    }
    buf.push(b' ');
    // Column 4 is a mask in 0..=7, one digit.
    buf.push(b'0' + fixed);
    buf.push(b' ');
    push_u64(buf, atom_id);
    buf.push(b'\n');
}

#[inline]
unsafe fn write_column_f64_raw(
    dst: *mut u8,
    ryu: &mut ryu::Buffer,
    slot: &mut FmtSlot,
    value: f64,
) -> usize {
    if value == 0.0 {
        if value.is_sign_negative() {
            unsafe { std::ptr::copy_nonoverlapping(b"-0.0".as_ptr(), dst, 4) };
            return 4;
        }
        unsafe { std::ptr::copy_nonoverlapping(b"0.0".as_ptr(), dst, 3) };
        return 3;
    }
    if (0.0..10_000.0).contains(&value) {
        let n = value as u32;
        if n as f64 == value {
            let s = small_int_text(n);
            unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), dst, s.len()) };
            return s.len();
        }
    }
    unsafe { write_round_trip_raw(dst, ryu, slot, value) }
}

#[inline]
unsafe fn write_round_trip_raw(
    dst: *mut u8,
    ryu: &mut ryu::Buffer,
    slot: &mut FmtSlot,
    value: f64,
) -> usize {
    if !value.is_finite() {
        let text = ryu.format(value).as_bytes();
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), dst, text.len()) };
        return text.len();
    }
    let bits = value.to_bits();
    if slot.bits == bits {
        if slot.state == 2 {
            let n = slot.len as usize;
            unsafe { std::ptr::copy_nonoverlapping(slot.text.as_ptr(), dst, n) };
            return n;
        }
        if slot.state == 1 {
            let n = unsafe { ryu::raw::format64(value, slot.text.as_mut_ptr()) };
            debug_assert!(n <= 24);
            slot.len = n as u8;
            slot.state = 2;
            unsafe { std::ptr::copy_nonoverlapping(slot.text.as_ptr(), dst, n) };
            return n;
        }
    }
    let n = unsafe {
        let slice = std::slice::from_raw_parts_mut(dst, 32);
        match encode_fixed_decimal(value, slice) {
            Some(n) => n,
            None => ryu::raw::format64(value, dst),
        }
    };
    debug_assert!(n <= 24);
    slot.bits = bits;
    slot.state = 1;
    n
}

fn push_scalar_line(
    buf: &mut Vec<u8>,
    ryu: &mut ryu::Buffer,
    slots: &mut [FmtSlot; 3],
    v: f64,
    prec: FloatFormat,
    fixed: u8,
    atom_id: u64,
) {
    match prec {
        FloatFormat::RoundTrip => push_round_trip(buf, ryu, Some(&mut slots[0]), v),
        FloatFormat::DecimalPlaces(_) => push_f64(buf, ryu, v, prec),
    }
    buf.push(b' ');
    push_u64(buf, u64::from(fixed));
    buf.push(b' ');
    push_u64(buf, atom_id);
    buf.push(b'\n');
}

/// Record `units.time` for a frame whose velocities are in the natural unit.
///
/// Versions 1, 2, and every minor of major 3 store those numbers in the
/// natural unit whatever `units.time` says (CON-units.8, CON-units.9).
/// The label those versions record is the historical spelling. It is not
/// authoritative, and the published files of those versions use it
/// (CON-units.5). A rewrite that emits major 4 makes the label
/// authoritative (CON-units.10), so that path writes the symbol spelling.
/// A major 4 frame is left alone.
pub(crate) fn stamp_legacy_velocity_time(
    meta: &mut BTreeMap<String, Value>,
    spec_version: u32,
    has_velocity: bool,
) {
    if !has_velocity || spec_version >= 4 {
        return;
    }
    let mut units = match meta.get(meta::UNITS).cloned() {
        Some(Value::Object(map)) => Value::Object(map),
        Some(_) => return,
        None => crate::units::default_v3_units_json(),
    };
    if let Some(object) = units.as_object_mut() {
        object.insert(
            "time".to_string(),
            Value::String(crate::units::HISTORICAL_NATURAL_TIME.to_string()),
        );
        meta.insert(meta::UNITS.to_string(), units);
    }
}

/// Fill the length and energy keys CON-header.3 and CON-units.1 imply.
///
/// An absent length is angstrom. An absent energy is eV, which is what
/// [`crate::units::default_v3_units_json`] writes when the file had no
/// units object. A key that is present is left alone, including an
/// invalid one (CON-units.14).
fn materialize_header_units(meta: &mut BTreeMap<String, Value>) {
    let Some(serde_json::Value::Object(object)) = meta.get_mut(meta::UNITS) else {
        return;
    };
    if !object.contains_key("length") {
        object.insert("length".to_string(), Value::String("angstrom".to_string()));
    }
    if !object.contains_key("energy") {
        object.insert("energy".to_string(), Value::String("eV".to_string()));
    }
}

/// Metadata a language binding emits for `frame`, without copying atoms.
///
/// [`ConFrameBuilder::build`] stamps `con_spec_minor` 1 when the key is
/// absent. A parsed frame does not carry that key unless the file did.
/// The stamp lives on the header. The atoms stay where the parser put them.
pub fn binding_metadata(frame: &ConFrame) -> BTreeMap<String, Value> {
    let mut meta = frame.header.metadata.to_map();
    meta.remove(meta::CON_SPEC_VERSION);
    meta.remove(meta::SECTIONS);
    let has_velocity = frame.has_velocities();
    stamp_legacy_velocity_time(&mut meta, frame.header.spec_version, has_velocity);
    // The builder writes the current spec and fills units when the file
    // omitted them. A binding rewrite has to emit that same header.
    if !meta.contains_key(meta::UNITS) {
        meta.insert(
            meta::UNITS.to_string(),
            crate::units::default_v3_units_json(),
        );
    }
    // A file may name units.time and still omit length. CON-header.3 reads
    // that as angstrom. Major 3 and later also require energy (CON-units.1),
    // the same default a missing units object already gets.
    materialize_header_units(&mut meta);
    if !meta.contains_key(meta::CON_SPEC_MINOR) {
        meta.insert(
            meta::CON_SPEC_MINOR.to_string(),
            Value::from(u64::from(crate::CON_SPEC_MINOR)),
        );
    }
    if !meta.contains_key(meta::CON_SPEC_PATCH) {
        meta.insert(
            meta::CON_SPEC_PATCH.to_string(),
            Value::from(u64::from(crate::CON_SPEC_PATCH)),
        );
    }
    meta
}

pub(crate) fn binding_metadata_with_minor_raw(
    frame: &ConFrame,
) -> (BTreeMap<String, Value>, Option<Box<str>>) {
    let minor_raw = frame.header.metadata.huge_minor_raw().map(Box::from);
    (binding_metadata(frame), minor_raw)
}

/// Same bytes as a binding rewrite, without rebuilding each atom.
pub fn binding_rewrite_frame(frame: &ConFrame) -> Result<ConFrame, crate::error::ParseError> {
    let mut out = frame.clone();
    let spec = binding_spec(frame);
    let (mut meta, minor_raw) = binding_metadata_with_minor_raw(frame);
    if spec < 4 {
        meta.remove(meta::CON_SPEC_PATCH);
    }
    out.header.metadata =
        crate::types::FrameMeta::from_map_with_minor_raw(meta, minor_raw.as_deref());
    // A parsed spec 1 frame keeps line 2 as free text. The bound writer
    // emits the binding major as JSON, so the rewrite does too.
    out.header.spec_version = spec;
    Ok(out)
}

// Implementation block specifically for when the writer is a `File`.
impl ConFrameWriter<File> {
    /// Creates a new `ConFrameWriter` that writes to a file at the given path.
    ///
    /// The file is truncated now and grows with each frame, so other programs
    /// can follow it, and a writer that is dropped early leaves the frames
    /// written so far. [`write_frame_refs_to_path`] replaces a file in one step.
    pub fn from_path<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let file = File::create(path)?;
        Ok(Self::new(file))
    }

    /// Creates a new `ConFrameWriter` that writes to a file with a custom precision.
    pub fn from_path_with_precision<P: AsRef<Path>>(path: P, precision: usize) -> io::Result<Self> {
        let file = File::create(path)?;
        Ok(Self::with_precision(file, precision))
    }

    /// Opens an uncompressed file for appending.
    ///
    /// The file is created when it does not exist. A non-empty file that does
    /// not end in a newline receives one, so the next frame header starts on
    /// its own line. A file this writer produced already ends in a newline,
    /// and appending the remaining frames reproduces one whole-file write.
    /// Gzip and zstd paths are refused: a compressed member cannot be extended.
    ///
    /// `write_frame` fills a one-frame scratch buffer and a [`std::io::BufWriter`].
    /// [`Self::flush`] pushes that buffer to the file before the writer is dropped.
    ///
    /// ```
    /// use readcon_core::iterators::read_all_frames;
    /// use readcon_core::types::ConFrameBuilder;
    /// use readcon_core::writer::ConFrameWriter;
    /// let scratch = tempfile::tempdir().unwrap();
    /// let path = scratch.path().join("readcon-append-doc.con");
    /// let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
    /// builder.add_atom("H", 0.0, 0.0, 0.0, [false; 3], 1, 1.0);
    /// let frame = builder.build().unwrap();
    /// {
    ///     let mut writer = ConFrameWriter::from_path(&path).unwrap();
    ///     writer.write_frame(&frame).unwrap();
    ///     writer.flush().unwrap();
    /// }
    /// {
    ///     let mut writer = ConFrameWriter::from_path_append(&path).unwrap();
    ///     writer.write_frame(&frame).unwrap();
    ///     writer.flush().unwrap();
    /// }
    /// let frames = read_all_frames(&path).unwrap();
    /// assert_eq!(frames.len(), 2);
    /// let _ = std::fs::remove_file(&path);
    /// ```
    pub fn from_path_append<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        Ok(Self::new(open_uncompressed_append(path.as_ref())?))
    }

    /// Opens an uncompressed file for appending with a fixed decimal precision.
    pub fn from_path_append_with_precision<P: AsRef<Path>>(
        path: P,
        precision: usize,
    ) -> io::Result<Self> {
        Ok(Self::with_precision(
            open_uncompressed_append(path.as_ref())?,
            precision,
        ))
    }
}

/// Opens `path` at the end. See [`ConFrameWriter::from_path_append`].
pub(crate) fn open_uncompressed_append(path: &Path) -> io::Result<File> {
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str())
        && (ext == "gz" || ext == "zst")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "append is only supported for an uncompressed file",
        ));
    }
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    let len = file.seek(SeekFrom::End(0))?;
    if len > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            file.write_all(b"\n")?;
        }
    }
    Ok(file)
}

/// Serializes `frames` to CON bytes. No file is created.
///
/// The bytes match [`ConFrameWriter::from_path`] writing the same frames.
pub fn write_frames_to_vec(frames: &[ConFrame]) -> Result<Vec<u8>, WriteError> {
    write_frames_to_vec_with_threads(frames, 1, None, false)
}

/// Serializes `frames` to CON bytes.
///
/// `workers < 2` is [`write_frames_to_vec`]. Two or more workers format
/// disjoint frame runs into private buffers and concatenate those buffers
/// in file order. One wide frame formats its coordinate rows the same way.
/// The bytes match a serial write.
pub fn write_frames_to_vec_with_threads(
    frames: &[ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
) -> Result<Vec<u8>, WriteError> {
    let refs: Vec<&ConFrame> = frames.iter().collect();
    write_frame_refs_with_threads(&refs, workers, precision, canonical)
}

fn destination_dir(path: &Path) -> std::path::PathBuf {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    }
}

/// `.readcon-write-<pid>-<random>.tmp`.
///
/// The 64 random bits keep apart two nodes that share the directory, and the
/// pid a forked child that inherited the generator.
pub(crate) fn scratch_name(dir: &Path) -> std::path::PathBuf {
    use std::hash::{BuildHasher, Hasher};
    let random = std::hash::RandomState::new().build_hasher().finish();
    dir.join(format!(
        ".readcon-write-{}-{random:016x}.tmp",
        std::process::id()
    ))
}

/// Create `path`, or fail and leave alone the file that has that name.
///
/// A client that may read the file reads each page that a write covers only
/// in part, so `read` is for a file that will be mapped.
fn create_scratch(path: &Path, read: bool) -> io::Result<File> {
    let mut open = OpenOptions::new();
    open.read(read).write(true).create_new(true).open(path)
}

/// Give `file` the group and permission bits of the file at `dest` that it
/// replaces.
///
/// The owner can always read and write it, since the ranks of a job open it by
/// name. A filesystem that refuses the change keeps the mode of a new file.
fn keep_mode(file: &File, dest: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
        if let Ok(old) = std::fs::metadata(dest)
            && old.is_file()
            && let Ok(new) = file.metadata()
        {
            let mut mode = old.permissions().mode() & 0o777 | 0o600;
            if new.gid() != old.gid() && fchown(file, None, Some(old.gid())).is_err() {
                // Those bits were for another group. Allow what others may do.
                mode &= !0o070 | (mode & 0o007) << 3;
            }
            if new.permissions().mode() & 0o777 != mode {
                let _ = file.set_permissions(std::fs::Permissions::from_mode(mode));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (file, dest);
}

/// A file that is not the destination until [`Unpublished::commit`].
struct Unpublished {
    file: File,
    class: FsClass,
    /// The name of `file` until it is published, if it has one.
    scratch: Option<std::path::PathBuf>,
}

impl Drop for Unpublished {
    fn drop(&mut self) {
        if let Some(path) = &self.scratch {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Unpublished {
    fn create(dest: &Path) -> io::Result<Self> {
        let dir = destination_dir(dest);
        // An SMB server deletes an unnamed file when it is closed, also after
        // the file was linked and has taken the place of `dest`.
        let remote = crate::fsclass::known_remote(&dir);
        if !remote && let Some(file) = open_unnamed(&dir) {
            let class = FsClass::of_file(&file);
            if class != FsClass::Network {
                keep_mode(&file, dest);
                return Ok(Self {
                    file,
                    class,
                    scratch: None,
                });
            }
        }
        Self::named(dest, !remote)
    }

    fn named(dest: &Path, read: bool) -> io::Result<Self> {
        let scratch = scratch_name(&destination_dir(dest));
        let mut file = create_scratch(&scratch, read)?;
        keep_mode(&file, dest);
        let class = FsClass::of_file(&file);
        // Only now the first file on a server is known to be remote.
        if read
            && class == FsClass::Network
            && let Ok(again) = OpenOptions::new().write(true).open(&scratch)
        {
            file = again;
        }
        Ok(Self {
            file,
            class,
            scratch: Some(scratch),
        })
    }

    /// Give other processes a name for this inode. [`Self::commit`] publishes
    /// that name, so a ranked write does not grow a second publisher.
    #[cfg(feature = "mpi")]
    fn expose(&mut self, dest: &Path) -> io::Result<std::path::PathBuf> {
        if let Some(path) = &self.scratch {
            return Ok(path.clone());
        }
        let path = scratch_name(&destination_dir(dest));
        link_unnamed(&self.file, &path, None)?;
        self.scratch = Some(path.clone());
        Ok(path)
    }

    /// Replace `dest` with this file. A failure removes the scratch name.
    fn commit(mut self, dest: &Path) -> io::Result<()> {
        crate::fsclass::settle_as(self.class, &self.file)?;
        if let Some(scratch) = &self.scratch {
            rename_over(scratch, dest)?;
        } else if link_unnamed(&self.file, dest, None).is_err() {
            // `dest` exists, so this file needs a name that can replace it.
            let scratch = scratch_name(&destination_dir(dest));
            link_unnamed(&self.file, &scratch, Some(dest))?;
        }
        self.scratch = None;
        Ok(())
    }
}

/// Rename `from` to `dest`, which other nodes may be replacing or reading.
///
/// An NFS client then returns ETXTBSY, and an SMB server EACCES, for a short
/// time. The last error is the one that counts.
fn rename_over(from: &Path, dest: &Path) -> io::Result<()> {
    retry_busy(|| std::fs::rename(from, dest), std::thread::sleep)
}

fn retry_busy(
    mut rename: impl FnMut() -> io::Result<()>,
    mut wait: impl FnMut(std::time::Duration),
) -> io::Result<()> {
    use io::ErrorKind::{ExecutableFileBusy, PermissionDenied};
    for millis in [1, 10, 100] {
        match rename() {
            Err(err) if matches!(err.kind(), ExecutableFileBusy | PermissionDenied) => {
                wait(std::time::Duration::from_millis(millis));
            }
            done => return done,
        }
    }
    rename()
}

/// Replace `dest` with `bytes` by way of a named scratch, so without the
/// child process that publishes an unnamed one.
pub(crate) fn publish_bytes(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut staged = Unpublished::named(dest, false)?;
    staged.file.write_all(bytes)?;
    staged.commit(dest)
}

/// A file other ranks can open, published by [`Unpublished::commit`].
#[cfg(feature = "mpi")]
pub(crate) struct SharedStore {
    staged: Unpublished,
    path: std::path::PathBuf,
}

/// Allocate one fresh file of `len` bytes in `dest`'s directory.
///
/// Rank 0 calls this. The returned path is the inode the other ranks open.
/// [`commit_shared_store`] is the only publish.
#[cfg(feature = "mpi")]
pub(crate) fn begin_shared_store(dest: &Path, len: u64) -> io::Result<SharedStore> {
    if let Some(parent) = dest.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut staged = Unpublished::create(dest)?;
    // A server would need one more request, and the commit asks it anyway
    // whether the bytes fit.
    if staged.class != FsClass::Network {
        allocate_len(&staged.file, len)?;
    }
    let path = staged.expose(dest)?;
    Ok(SharedStore { staged, path })
}

#[cfg(feature = "mpi")]
pub(crate) fn commit_shared_store(store: SharedStore, dest: &Path) -> io::Result<()> {
    store.staged.commit(dest)
}

#[cfg(feature = "mpi")]
impl SharedStore {
    pub(crate) fn file(&self) -> &File {
        &self.staged.file
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

pub(crate) fn allocate_len(file: &File, total: u64) -> io::Result<()> {
    if total == 0 {
        return Ok(());
    }
    // `libc::fallocate` is Linux and Android. `libc::posix_fallocate` is
    // FreeBSD. macOS libSystem has neither: a declared `posix_fallocate`
    // fails the link. `fcntl(F_PREALLOCATE)` reserves the bytes there, and
    // `set_len` makes the logical size exact because that call does not.
    // Windows and every other host only call `set_len`. `EOPNOTSUPP`,
    // `ENOTSUP`, `ENOSYS`, and `EINVAL` mean this filesystem rejected the
    // reserve, so `set_len` still runs. `ENOSPC` and every other error are
    // returned.
    let current = file.metadata()?.len();
    if current > total {
        return file.set_len(total);
    }
    if current < total {
        reserve_len(file, total)?;
        if file.metadata()?.len() != total {
            file.set_len(total)?;
        }
    }
    Ok(())
}

fn reserve_len(file: &File, total: u64) -> io::Result<()> {
    #[cfg(all(
        not(miri),
        any(
            target_os = "linux",
            target_os = "android",
            target_os = "freebsd",
            target_os = "macos"
        )
    ))]
    {
        if let Err(err) = reserve_blocks(file, total)
            && !reserve_unsupported(&err)
        {
            return Err(err);
        }
    }
    #[cfg(any(
        miri,
        not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "freebsd",
            target_os = "macos"
        ))
    ))]
    {
        let _ = (file, total);
    }
    Ok(())
}

#[cfg(all(not(miri), any(target_os = "linux", target_os = "android")))]
fn reserve_blocks(file: &File, total: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // `off_t` has 32 bits on some systems. `set_len` takes any length.
    let total =
        libc::off_t::try_from(total).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let rc = unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, total) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(not(miri), target_os = "freebsd"))]
fn reserve_blocks(file: &File, total: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // `posix_fallocate` returns the error number. It does not return `-1`.
    let rc = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, total as libc::off_t) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(rc))
    }
}

#[cfg(all(not(miri), target_os = "macos"))]
fn reserve_blocks(file: &File, total: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let extra = total.saturating_sub(file.metadata()?.len());
    if extra == 0 {
        return Ok(());
    }
    // `F_PEOFPOSMODE` reserves `fst_length` bytes at the physical end.
    // The file is shorter than `total`, so this is the gap, not a second copy.
    // `fcntl(2)`: `F_ALLOCATECONTIG` alone can succeed after a short
    // allocation. A shortfall returns `ENOSPC` only when `F_ALLOCATEALL`
    // is set, so both calls set it. The retry drops the contiguous demand.
    let mut store = libc::fstore_t {
        fst_flags: libc::F_ALLOCATECONTIG | libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: extra as libc::off_t,
        fst_bytesalloc: 0,
    };
    let fd = file.as_raw_fd();
    let rc = unsafe { libc::fcntl(fd, libc::F_PREALLOCATE, &mut store) };
    if rc != -1 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() != Some(libc::ENOSPC) {
        return Err(err);
    }
    store.fst_flags = libc::F_ALLOCATEALL;
    store.fst_bytesalloc = 0;
    let rc = unsafe { libc::fcntl(fd, libc::F_PREALLOCATE, &mut store) };
    if rc == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(all(
    not(miri),
    any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "macos"
    )
))]
fn reserve_unsupported(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(code)
            if code == libc::EOPNOTSUPP
                || code == libc::ENOTSUP
                || code == libc::ENOSYS
                || code == libc::EINVAL
    )
}

/// How a fresh ranked file is filled after it has been allocated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RankedStore {
    /// Each rank pwrites its frames at the offsets from the layout pass.
    Parallel,
    /// Rank 0 receives every slice and pwrites them in order.
    Sequential,
    /// Each rank calls `MPI_File_write_at_all` on the preallocated scratch.
    MpiIo,
}

/// `READCON_RANKED_WRITE=parallel`, `sequential`, or `mpiio`.
/// Anything else is an error.
pub(crate) fn ranked_store_override(value: &str) -> Result<RankedStore, String> {
    match value {
        "parallel" => Ok(RankedStore::Parallel),
        "sequential" => Ok(RankedStore::Sequential),
        "mpiio" => Ok(RankedStore::MpiIo),
        _ => Err(format!(
            "READCON_RANKED_WRITE={value} is not parallel, sequential, or mpiio"
        )),
    }
}

/// In-process form of a ranked write.
///
/// `slices` are the rank-ordered byte ranges. `rewrite == false` is the
/// default: one fresh file, published by one rename, and no
/// `.rewrite` sibling. One process already holds every slice, so it pwrites
/// them at their offsets on every filesystem, and `READCON_RANKED_WRITE` is
/// only checked.
/// `rewrite == true` fills `path.rewrite` and renames it over `path`.
/// `keep_spare` parks the previous inode at that name.
pub fn publish_ranked_slices(
    path: &Path,
    slices: &[&[u8]],
    rewrite: bool,
    keep_spare: bool,
) -> io::Result<()> {
    let total: u64 = slices.iter().map(|slice| slice.len() as u64).sum();
    if rewrite {
        return fill_spare(
            path,
            keep_spare,
            |err| err,
            |file| {
                if file.metadata()?.len() != total {
                    file.set_len(total)?;
                }
                write_slices_at(file, slices)
            },
        );
    }
    if let Ok(value) = std::env::var("READCON_RANKED_WRITE") {
        ranked_store_override(&value)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
    }
    let _ = std::fs::create_dir_all(destination_dir(path));
    let staged = Unpublished::named(path, false)?;
    allocate_len(&staged.file, total)?;
    write_slices_at(&staged.file, slices)?;
    staged.commit(path)
}

fn write_slices_at(file: &File, slices: &[&[u8]]) -> io::Result<()> {
    let mut offset = 0u64;
    for slice in slices {
        pwrite_full(file, slice, offset)?;
        offset += slice.len() as u64;
    }
    Ok(())
}

/// Name the unnamed inode of `file` `scratch`, and with `dest` rename that
/// name onto it. A failure leaves no name behind.
///
/// The two steps run in a child process, which a kill of this process does
/// not stop, so the scratch name does not outlive the publish. They share
/// memory, so an out-of-memory kill or, before Linux 5.16, a core dump can.
#[cfg(target_os = "linux")]
fn link_unnamed(file: &File, scratch: &Path, dest: Option<&Path>) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    let c_path = |path: &Path| CString::new(path.as_os_str().as_encoded_bytes());
    let from = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    let name = c_path(scratch)?;
    let dest = dest.map(c_path).transpose()?;
    // Only system calls: a child of a threaded process may not allocate.
    let run = || unsafe {
        let errno = || *libc::__errno_location();
        let (cwd, follow) = (libc::AT_FDCWD, libc::AT_SYMLINK_FOLLOW);
        if libc::linkat(cwd, from.as_ptr(), cwd, name.as_ptr(), follow) != 0 {
            return errno();
        }
        if let Some(dest) = &dest
            && libc::rename(name.as_ptr(), dest.as_ptr()) != 0
        {
            let code = errno();
            libc::unlink(name.as_ptr());
            return code;
        }
        0
    };
    // TSan cannot continue in a child of a threaded process.
    let code = if dest.is_none() || cfg!(tsan_run) {
        run()
    } else {
        in_child(run).inspect_err(|_| {
            let _ = std::fs::remove_file(scratch);
        })?
    };
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// Only Linux has unnamed files.
#[cfg(not(target_os = "linux"))]
fn link_unnamed(_: &File, _: &Path, _: Option<&Path>) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Whether a child may use the memory of this process.
///
/// ASan and MSan do not know the stack of such a child. glibc before 2.24
/// clears the thread id that the child shares with its caller.
#[cfg(target_os = "linux")]
fn child_may_share_memory() -> bool {
    #[cfg(target_env = "gnu")]
    {
        // SAFETY: glibc returns a constant string.
        let version = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) };
        let minor = version.to_str().ok().and_then(|text| {
            let minor = text.strip_prefix("2.")?.split('.').next()?;
            minor.parse::<u32>().ok()
        });
        if minor.is_none_or(|minor| minor < 24) {
            return false;
        }
    }
    !cfg!(any(asan_run, msan_run))
}

/// A number in a page that a forked child shares with its parent.
#[cfg(target_os = "linux")]
struct SharedCode(*mut libc::c_void);

#[cfg(target_os = "linux")]
impl SharedCode {
    const LEN: usize = size_of::<AtomicI32>();

    fn new(code: i32) -> Option<Self> {
        let access = libc::PROT_READ | libc::PROT_WRITE;
        let flags = libc::MAP_SHARED | libc::MAP_ANONYMOUS;
        let page = unsafe { libc::mmap(std::ptr::null_mut(), Self::LEN, access, flags, -1, 0) };
        (page != libc::MAP_FAILED).then(|| {
            let shared = Self(page);
            shared.code().store(code, Ordering::Release);
            shared
        })
    }

    fn code(&self) -> &AtomicI32 {
        // SAFETY: the page is mapped until the drop, and starts with zeros.
        unsafe { &*self.0.cast() }
    }
}

#[cfg(target_os = "linux")]
impl Drop for SharedCode {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.0, Self::LEN) };
    }
}

/// A child process that leaves its result in memory.
///
/// Its exit status is not used, because another wait of this program can take
/// it: a wait for any child finds a forked one, and with `__WALL` or
/// `__WCLONE` also one that shares memory. A pipe would do as well, but a
/// process that another thread forks can keep its write end open, and then a
/// read waits for a helper that was killed.
#[cfg(target_os = "linux")]
struct Child<'a> {
    pid: libc::pid_t,
    own: &'a AtomicI32,
    /// Used instead of `own` by a forked child.
    page: Option<SharedCode>,
}

#[cfg(target_os = "linux")]
impl Child<'_> {
    /// What a child that has not finished has left.
    const NOTHING: i32 = -1;

    /// Start a child that leaves what `run` returns in `own`, which holds
    /// [`Self::NOTHING`]. `run` may only make system calls.
    ///
    /// `fork` copies the page tables, which takes longer than the rest of a
    /// small write. This child uses the memory of its parent, as in
    /// `posix_spawn`, and is forked only where that is refused.
    ///
    /// The child that shares memory sends no `SIGCHLD` when it exits, so the
    /// program is not told of a child that it did not start.
    fn start<'a, F: Fn() -> i32>(run: &F, own: &'a AtomicI32) -> io::Result<Child<'a>> {
        extern "C" fn enter<F: Fn() -> i32>(job: *mut libc::c_void) -> libc::c_int {
            // SAFETY: `job` is a local of `start`, which waits.
            unsafe {
                let (run, own) = &*job.cast::<(&F, &AtomicI32)>();
                own.store(run(), Ordering::Release);
                libc::_exit(0)
            }
        }
        let mut stack = Vec::<u128>::with_capacity(4096);
        let mut job = (run, own);
        let mut page = None;
        // SAFETY: `CLONE_VFORK` stops this thread until the child has exited,
        // so `run`, the stack and errno have one user at a time. The stack
        // grows down on every Linux target of Rust. No signal handler can run
        // on it, since all signals are blocked. A kill of this process leaves
        // the memory mapped until the child exits.
        unsafe {
            let mut all = std::mem::zeroed::<libc::sigset_t>();
            let mut old = std::mem::zeroed::<libc::sigset_t>();
            libc::sigfillset(&mut all);
            libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old);
            let mut pid = -1;
            if child_may_share_memory() {
                let top = stack.as_mut_ptr().add(stack.capacity());
                let flags = libc::CLONE_VM | libc::CLONE_VFORK;
                pid = libc::clone(enter::<F>, top.cast(), flags, (&raw mut job).cast());
            }
            if pid < 0 {
                page = SharedCode::new(Self::NOTHING);
                if let Some(page) = &page {
                    pid = libc::fork();
                    if pid == 0 {
                        page.code().store(run(), Ordering::Release);
                        libc::_exit(0);
                    }
                }
            }
            let started = match pid {
                0.. => Ok(Child { pid, own, page }),
                _ => Err(io::Error::last_os_error()),
            };
            libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
            started
        }
    }

    /// The result, once the child has exited.
    fn wait(self) -> io::Result<i32> {
        // `ECHILD` says that the child has exited and another wait took it.
        while unsafe { libc::waitpid(self.pid, std::ptr::null_mut(), libc::__WALL) } < 0
            && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
        {}
        let left = self.page.as_ref().map_or(self.own, SharedCode::code);
        match left.load(Ordering::Acquire) {
            Self::NOTHING => Err(io::Error::other("the publishing process was killed")),
            code => Ok(code),
        }
    }
}

/// The errno, or 0, that `run` returns in a child process.
#[cfg(target_os = "linux")]
fn in_child(run: impl Fn() -> i32) -> io::Result<i32> {
    let own = AtomicI32::new(Child::NOTHING);
    Child::start(&run, &own)?.wait()
}

fn open_unnamed(dir: &Path) -> Option<File> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::FromRawFd;
        let bytes = dir.as_os_str().as_encoded_bytes();
        let c_dir = std::ffi::CString::new(bytes).ok()?;
        let fd = unsafe { libc::open(c_dir.as_ptr(), libc::O_TMPFILE | libc::O_RDWR, 0o666) };
        if fd < 0 {
            return None;
        }
        Some(unsafe { File::from_raw_fd(fd) })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        None
    }
}

fn begin_unpublished(path: &Path) -> Result<Unpublished, WriteError> {
    Unpublished::create(path).map_err(WriteError::Io)
}

fn finish_unpublished(
    staged: Unpublished,
    dest: &Path,
    result: Result<(), WriteError>,
) -> Result<(), WriteError> {
    match result {
        Ok(()) => staged.commit(dest).map_err(WriteError::Io),
        Err(err) => Err(err),
    }
}

/// Replace `dest` with the bytes `write` stores, or leave `dest` untouched.
/// Returns what `write` returns.
pub(crate) fn publish_new<T, E>(
    dest: &Path,
    map_io: impl Fn(io::Error) -> E,
    write: impl FnOnce(&mut File) -> Result<T, E>,
) -> Result<T, E> {
    let mut staged = Unpublished::create(dest).map_err(&map_io)?;
    let done = write(&mut staged.file)?;
    staged.commit(dest).map_err(map_io)?;
    Ok(done)
}

/// [`publish_new`] for a file that was always written in place.
///
/// It still is where a rename does not do: `dest` is a link, a device or a
/// pipe, has other names, another owner or no write permission, or its
/// directory takes no new file. A failed write then leaves part of the text.
pub(crate) fn publish_or_truncate<E>(
    dest: &Path,
    map_io: impl Fn(io::Error) -> E,
    write: impl Fn(&mut File) -> Result<(), E>,
) -> Result<(), E> {
    if can_replace(dest) {
        match Unpublished::create(dest) {
            Ok(mut staged) => {
                write(&mut staged.file)?;
                match staged.commit(dest) {
                    // A file can be a mount point of its own.
                    Err(err) if err.kind() == io::ErrorKind::ResourceBusy => {}
                    done => return done.map_err(map_io),
                }
            }
            Err(err) => match err.kind() {
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {}
                _ => return Err(map_io(err)),
            },
        }
    }
    let mut file = File::create(dest).map_err(&map_io)?;
    write(&mut file)?;
    crate::fsclass::settle(&file).map_err(map_io)
}

/// Whether a new file at `dest` can stand for the one that is there, if any.
fn can_replace(dest: &Path) -> bool {
    let old = match std::fs::symlink_metadata(dest) {
        Ok(old) => old,
        Err(err) => return err.kind() == io::ErrorKind::NotFound,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: the call has no conditions and cannot fail.
        if old.nlink() != 1 || old.uid() != unsafe { libc::geteuid() } {
            return false;
        }
    }
    // The open asks for the permission. It would block on a pipe.
    old.is_file() && OpenOptions::new().write(true).open(dest).is_ok()
}

fn mass_runs(masses: &[f64]) -> (Vec<usize>, Vec<f64>) {
    let mut counts = Vec::new();
    let mut values = Vec::new();
    let mut index = 0usize;
    while index < masses.len() {
        let mass = masses[index];
        let bits = mass.to_bits();
        let mut count = 1usize;
        while index + count < masses.len() && masses[index + count].to_bits() == bits {
            count += 1;
        }
        counts.push(count);
        values.push(mass);
        index += count;
    }
    (counts, values)
}

fn column_fixed(fixed: Option<&[f64]>, index: usize) -> u8 {
    let flags = match fixed {
        Some(bits) => {
            let base = index * 3;
            [
                bits[base] != 0.0,
                bits[base + 1] != 0.0,
                bits[base + 2] != 0.0,
            ]
        }
        None => [false, false, false],
    };
    written_fixed_flag(flags, crate::CON_SPEC_VERSION)
}

/// Spellings of `0.0` ..= `9999.0`, the form `encode_fixed_decimal` emits
/// for those integers. A lattice coordinate hits this table instead of the
/// general float formatter.
#[inline]
fn small_int_text(n: u32) -> &'static [u8] {
    use std::sync::OnceLock;
    const LIMIT: u32 = 10_000;
    static TABLE: OnceLock<(Vec<u8>, Vec<u32>)> = OnceLock::new();
    let (text, off) = TABLE.get_or_init(|| {
        let mut bytes = Vec::with_capacity(LIMIT as usize * 6);
        let mut off = Vec::with_capacity(LIMIT as usize + 1);
        off.push(0u32);
        for value in 0..LIMIT {
            let mut tmp = [0u8; 8];
            let mut i = tmp.len();
            let mut n = value;
            if n == 0 {
                i -= 1;
                tmp[i] = b'0';
            } else {
                while n > 0 {
                    i -= 1;
                    tmp[i] = b'0' + (n % 10) as u8;
                    n /= 10;
                }
            }
            bytes.extend_from_slice(&tmp[i..]);
            bytes.extend_from_slice(b".0");
            off.push(bytes.len() as u32);
        }
        (bytes, off)
    });
    let n = n as usize;
    &text[off[n] as usize..off[n + 1] as usize]
}

#[inline]
fn push_column_f64(buf: &mut Vec<u8>, ryu: &mut ryu::Buffer, slot: &mut FmtSlot, value: f64) {
    // `-0.0` compares equal to `0.0`, and ryu keeps the sign.
    if value == 0.0 {
        buf.extend_from_slice(if value.is_sign_negative() {
            b"-0.0"
        } else {
            b"0.0"
        });
        return;
    }
    if (0.0..10_000.0).contains(&value) {
        let n = value as u32;
        if n as f64 == value {
            buf.extend_from_slice(small_int_text(n));
            return;
        }
    }
    push_round_trip(buf, ryu, Some(slot), value);
}

/// Decimal form of a sequential atom id. Incrementing the last digit is the
/// common step; a run of nines carries once per power of ten.
struct IdDigits {
    buf: [u8; 20],
    start: usize,
}

impl IdDigits {
    fn from_u64(mut n: u64) -> Self {
        let mut buf = [b'0'; 20];
        let mut i = 20usize;
        if n == 0 {
            return Self { buf, start: 19 };
        }
        while n > 0 {
            i -= 1;
            buf[i] = b'0' + (n % 10) as u8;
            n /= 10;
        }
        Self { buf, start: i }
    }

    fn text(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    fn bump(&mut self) {
        let mut i = self.buf.len() - 1;
        loop {
            if self.buf[i] < b'9' {
                self.buf[i] += 1;
                if i < self.start {
                    self.start = i;
                }
                return;
            }
            self.buf[i] = b'0';
            if i == 0 {
                return;
            }
            i -= 1;
        }
    }
}

fn push_column_line(
    buf: &mut Vec<u8>,
    ryu: &mut ryu::Buffer,
    slots: &mut [FmtSlot; 3],
    xyz: [f64; 3],
    mask: u8,
    id: &[u8],
) {
    push_column_f64(buf, ryu, &mut slots[0], xyz[0]);
    buf.push(b' ');
    push_column_f64(buf, ryu, &mut slots[1], xyz[1]);
    buf.push(b' ');
    push_column_f64(buf, ryu, &mut slots[2], xyz[2]);
    buf.push(b' ');
    buf.push(b'0' + mask);
    buf.push(b' ');
    buf.extend_from_slice(id);
    buf.push(b'\n');
}

fn format_column_span(
    positions: &[f64],
    extra: Option<&[f64]>,
    fixed: Option<&[f64]>,
    start: usize,
    end: usize,
) -> (Vec<u8>, Vec<u8>) {
    let n = end - start;
    let mut coord = Vec::with_capacity(n.saturating_mul(32));
    let mut side = if extra.is_some() {
        Vec::with_capacity(n.saturating_mul(32))
    } else {
        Vec::new()
    };
    append_column_span(&mut coord, &mut side, positions, extra, fixed, start, end);
    (coord, side)
}

fn append_column_span(
    coord: &mut Vec<u8>,
    side: &mut Vec<u8>,
    positions: &[f64],
    extra: Option<&[f64]>,
    fixed: Option<&[f64]>,
    start: usize,
    end: usize,
) {
    let mut ryu = ryu::Buffer::new();
    let mut slots = [FmtSlot::new(); 3];
    let mut side_slots = [FmtSlot::new(); 3];
    let mut ids = IdDigits::from_u64(start as u64);
    for index in start..end {
        let base = index * 3;
        let mask = column_fixed(fixed, index);
        let mut id_buf = [0u8; 20];
        let id_len = ids.text().len();
        id_buf[..id_len].copy_from_slice(ids.text());
        let id = &id_buf[..id_len];
        push_column_line(
            coord,
            &mut ryu,
            &mut slots,
            [positions[base], positions[base + 1], positions[base + 2]],
            mask,
            id,
        );
        if let Some(values) = extra {
            push_column_line(
                side,
                &mut ryu,
                &mut side_slots,
                [values[base], values[base + 1], values[base + 2]],
                mask,
                id,
            );
        }
        ids.bump();
    }
}

fn format_column_parallel(
    positions: &[f64],
    extra: Option<&[f64]>,
    fixed: Option<&[f64]>,
    start: usize,
    end: usize,
    workers: usize,
) -> (Vec<u8>, Vec<u8>) {
    let span = end - start;
    if workers < 2 || span < WIDE_ATOM_GRAIN {
        return format_column_span(positions, extra, fixed, start, end);
    }
    let workers = workers.min(span);
    let mut bounds = Vec::with_capacity(workers);
    for worker in 0..workers {
        let from = start + span * worker / workers;
        let to = start + span * (worker + 1) / workers;
        if from < to {
            bounds.push((from, to));
        }
    }
    let mut parts = Vec::with_capacity(bounds.len());
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(bounds.len());
        for (from, to) in bounds {
            handles
                .push(scope.spawn(move || format_column_span(positions, extra, fixed, from, to)));
        }
        for handle in handles {
            parts.push(handle.join().unwrap_or_else(|_| (Vec::new(), Vec::new())));
        }
    });
    let mut coord = Vec::new();
    let mut side = Vec::new();
    for (rows, extra_rows) in parts {
        coord.extend_from_slice(&rows);
        side.extend_from_slice(&extra_rows);
    }
    (coord, side)
}

#[allow(clippy::too_many_arguments)]
fn column_header(
    cell: &[f64],
    counts: &[usize],
    mass_values: &[f64],
    symbol: &str,
    has_velocity: bool,
    has_force: bool,
    written_spec: u32,
    written_patch: Option<u32>,
) -> Result<Vec<u8>, WriteError> {
    let mut builder =
        ConFrameBuilder::new([cell[0], cell[1], cell[2]], [cell[3], cell[4], cell[5]]);
    builder
        .prebox_header("readcon")
        .postbox_header(["0 0".to_string(), "0 0".to_string()])
        .add_atom(symbol, 0.0, 0.0, 0.0, [false; 3], 0, mass_values[0]);
    if has_velocity {
        builder.with_velocity([0.0, 0.0, 0.0]);
    }
    if has_force {
        builder.with_force([0.0, 0.0, 0.0]);
    }
    // The builder stamps the current patch unless `con_spec_patch` is set.
    if let Some(patch) = written_patch {
        let mut given = BTreeMap::new();
        given.insert(
            meta::CON_SPEC_PATCH.to_string(),
            Value::from(u64::from(patch)),
        );
        builder.metadata(given);
    }
    let mut frame = builder.build().map_err(WriteError::Format)?;
    let kept_patch =
        written_patch.and_then(|_| frame.header.metadata.to_map().remove(meta::CON_SPEC_PATCH));
    frame.header.natm_types = counts.len();
    frame.header.natms_per_type = counts.to_vec();
    frame.header.masses_per_type = mass_values.to_vec();
    frame.header.postbox_header = ["0 0".to_string(), "0 0".to_string()];
    frame.header.prebox_header = crate::types::PreboxHeader::new("readcon");
    // Spec 2 in the stored header, so the binding stamp records the natural
    // time unit. `written_spec` is the major on the line. Major 3 is the
    // measurement file. Major 4 is the current writer.
    frame.header.spec_version = 2;
    let mut metadata = BTreeMap::new();
    metadata.insert(meta::CON_SPEC_MINOR.to_string(), json!(1));
    metadata.insert(meta::CON_SPEC_VERSION.to_string(), json!(2));
    if let Some(patch) = kept_patch {
        metadata.insert(meta::CON_SPEC_PATCH.to_string(), patch);
    }
    frame.header.metadata = crate::types::FrameMeta::from_map(metadata);
    binding_header_bytes_at(&frame, written_spec)
}

#[allow(clippy::too_many_arguments)]
/// Write binding CON text from column slices, without a per-atom object.
///
/// `workers` of 0 uses one thread per physical core. The bytes match
/// [`ConFrameWriter::write_frame_bound`] of the frame those columns describe.
pub fn write_binding_columns(
    path: &Path,
    n_frames: usize,
    n_atoms: usize,
    positions: &[f64],
    masses: &[f64],
    cell: &[f64],
    fixed: Option<&[f64]>,
    velocities: Option<&[f64]>,
    forces: Option<&[f64]>,
    symbol: &str,
    workers: usize,
) -> Result<(), WriteError> {
    let mut file_bytes = Vec::new();
    format_binding_columns(
        &mut file_bytes,
        n_frames,
        n_atoms,
        positions,
        masses,
        cell,
        fixed,
        velocities,
        forces,
        symbol,
        workers,
        crate::CON_SPEC_VERSION,
        None,
    )?;
    publish_new(path, WriteError::Io, |file| {
        file.write_all(&file_bytes).map_err(WriteError::Io)
    })
}

/// Append the text [`write_binding_columns`] writes for these frames.
///
/// Frames are formatted one after another, so appending consecutive runs
/// of frames gives the bytes of one call over all of them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn format_binding_columns(
    file_bytes: &mut Vec<u8>,
    n_frames: usize,
    n_atoms: usize,
    positions: &[f64],
    masses: &[f64],
    cell: &[f64],
    fixed: Option<&[f64]>,
    velocities: Option<&[f64]>,
    forces: Option<&[f64]>,
    symbol: &str,
    workers: usize,
    written_spec: u32,
    written_patch: Option<u32>,
) -> Result<(), WriteError> {
    let workers = if workers == 0 {
        physical_cores()
    } else {
        workers
    };
    for frame_index in 0..n_frames {
        let atom_base = frame_index * n_atoms;
        let pos = &positions[atom_base * 3..(atom_base + n_atoms) * 3];
        let mass = &masses[atom_base..atom_base + n_atoms];
        let box_cell = &cell[frame_index * 6..frame_index * 6 + 6];
        crate::types::check_cellpar_finite(box_cell)
            .map_err(|error| WriteError::Format(error.in_frame(frame_index as u64)))?;
        let flags = fixed.map(|bits| &bits[atom_base * 3..(atom_base + n_atoms) * 3]);
        let vel = velocities.map(|bits| &bits[atom_base * 3..(atom_base + n_atoms) * 3]);
        let force = forces.map(|bits| &bits[atom_base * 3..(atom_base + n_atoms) * 3]);
        let (counts, mass_values) = mass_runs(mass);
        let header = column_header(
            box_cell,
            &counts,
            &mass_values,
            symbol,
            vel.is_some(),
            force.is_some(),
            written_spec,
            written_patch,
        )?;
        file_bytes.extend_from_slice(&header);
        let mut offset = 0usize;
        let mut velocity_block = Vec::new();
        let mut force_block = Vec::new();
        for (type_idx, count) in counts.iter().copied().enumerate() {
            push_str_line(file_bytes, symbol);
            push_component_line(file_bytes, "Coordinates of Component", type_idx);
            if vel.is_some() {
                push_str_line(&mut velocity_block, symbol);
                push_component_line(&mut velocity_block, "Velocities of Component", type_idx);
            }
            if force.is_some() {
                push_str_line(&mut force_block, symbol);
                push_component_line(&mut force_block, "Forces of Component", type_idx);
            }
            if workers < 2 || count < WIDE_ATOM_GRAIN {
                append_column_span(
                    file_bytes,
                    &mut velocity_block,
                    pos,
                    vel,
                    flags,
                    offset,
                    offset + count,
                );
            } else {
                let (coord, side) =
                    format_column_parallel(pos, vel, flags, offset, offset + count, workers);
                file_bytes.extend_from_slice(&coord);
                velocity_block.extend_from_slice(&side);
            }
            if let Some(values) = force {
                if workers < 2 || count < WIDE_ATOM_GRAIN {
                    append_column_span(
                        &mut force_block,
                        &mut Vec::new(),
                        values,
                        None,
                        flags,
                        offset,
                        offset + count,
                    );
                } else {
                    let (rows, _) = format_column_parallel(
                        values,
                        None,
                        flags,
                        offset,
                        offset + count,
                        workers,
                    );
                    force_block.extend_from_slice(&rows);
                }
            }
            offset += count;
        }
        if vel.is_some() {
            file_bytes.push(b'\n');
            file_bytes.extend_from_slice(&velocity_block);
        }
        if force.is_some() {
            file_bytes.push(b'\n');
            file_bytes.extend_from_slice(&force_block);
        }
    }
    Ok(())
}

/// Write `frames` to `path`, replacing that path only after the bytes are complete.
///
/// `workers` below 2 uses the serial writer. `workers >= 2` with two or
/// more frames formats groups in parallel. One frame of at least 4096 atoms
/// formats its coordinate lines on those workers. `precision` is the decimal
/// count, or the writer default when `None`. `canonical` selects the
/// canonical header. `bind` writes each frame through [`ConFrameWriter::write_frame_bound`].
///
/// On Linux the store is an unnamed file (`O_TMPFILE`), so a killed writer
/// leaves neither a partial destination nor a scratch name. A named
/// `.readcon-write-*.tmp` is used on a remote filesystem and where `O_TMPFILE`
/// is unavailable, and that name is removed if the write fails. A symbolic link at `path` is
/// replaced and not followed.
pub fn write_frame_refs_to_path(
    path: &std::path::Path,
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<(), WriteError> {
    check_frames_cell_finite(frames)?;
    // One writer streams each frame to the file. Building the whole text
    // and copying it was a second pass the parallel paths do not pay.
    if workers < 2 {
        return write_serial_frames(path, frames, precision, canonical, bind);
    }
    if workers >= 2 && frames.len() >= 2 {
        return pipeline_frame_groups(path, frames, workers, precision, canonical, bind);
    }
    if workers >= 2 && frames.len() == 1 && frames[0].atom_data.len() >= WIDE_ATOM_GRAIN {
        let mut writer = match precision {
            Some(precision) => ConFrameWriter::with_precision(Vec::<u8>::new(), precision),
            None => ConFrameWriter::new(Vec::<u8>::new()),
        }
        .canonical(canonical)
        .parallel_atoms(workers);
        // Replace the destination only after the frame is complete. Opening
        // it first destroyed a file the serial writer would have left alone.
        let staged = begin_unpublished(path)?;
        writer.stream_file = Some(staged.file.try_clone().map_err(WriteError::Io)?);
        let result = if bind {
            writer.write_frame_bound(frames[0])
        } else {
            writer.write_frame(frames[0])
        };
        drop(writer);
        return finish_unpublished(staged, path, result);
    }
    let parts = formatted_parts(frames, workers, precision, canonical, bind)?;
    let mut staged = begin_unpublished(path)?;
    let result = if parts.len() == 1 {
        // One wide frame is already formatted in parallel row runs and
        // joined. A single write matches the disk; slicing it into pwrite
        // calls spent the gain on a second pass over the file.
        staged.file.write_all(&parts[0]).map_err(WriteError::Io)
    } else {
        let slices: Vec<&[u8]> = parts.iter().map(|part| part.as_slice()).collect();
        pwrite_borrowed(&staged.file, &slices).map_err(WriteError::Io)
    };
    finish_unpublished(staged, path, result)
}

pub(crate) fn rewrite_names(path: &Path) -> io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "rewrite path has no file name")
    })?;
    let mut spare_name = name.to_os_string();
    spare_name.push(".rewrite");
    let mut hold_name = name.to_os_string();
    hold_name.push(".rewrite-hold");
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    };
    Ok((dir.join(spare_name), dir.join(hold_name)))
}

/// The spare is the inode the next rewrite overwrites. A crash during the
/// name swap leaves that inode under the hold name; adopt it so the pages
/// are not thrown away.
pub(crate) fn open_rewrite_spare(path: &Path) -> io::Result<(std::path::PathBuf, File)> {
    let (spare, hold) = rewrite_names(path)?;
    if hold.exists() {
        if spare.exists() {
            std::fs::remove_file(&hold)?;
        } else {
            std::fs::rename(&hold, &spare)?;
        }
    }
    let mut open = OpenOptions::new();
    open.read(true).write(true).create(true).truncate(false);
    let file = open.open(&spare)?;
    keep_mode(&file, path);
    Ok((spare, file))
}

/// Replace `path` with the spare after `store` has filled it. Without
/// `keep_spare` a failure removes the spare too, since it may be what fills
/// the disk.
fn fill_spare<E>(
    path: &Path,
    keep_spare: bool,
    map_io: impl Fn(io::Error) -> E,
    store: impl FnOnce(&File) -> Result<(), E>,
) -> Result<(), E> {
    let (spare, file) = open_rewrite_spare(path).map_err(&map_io)?;
    let stored = store(&file).and_then(|()| crate::fsclass::settle(&file).map_err(&map_io));
    drop(file);
    if stored.is_err() && !keep_spare {
        let _ = std::fs::remove_file(&spare);
    }
    stored?;
    publish_rewrite(&spare, path, keep_spare).map_err(map_io)
}

/// Publish `spare` as `path`.
///
/// `path` keeps the previous complete file until `rename`. When
/// `keep_spare` is set, that inode is parked at the spare name so the next
/// same-length rewrite fills those pages. The spare then occupies a second
/// copy of the trajectory on disk. `keep_spare == false` drops it after the
/// rename, so the steady state is one file and the next rewrite allocates
/// again. A partial spare is never given the published name.
pub(crate) fn publish_rewrite(spare: &Path, path: &Path, keep_spare: bool) -> io::Result<()> {
    let (_, hold) = rewrite_names(path)?;
    if !keep_spare {
        if hold.exists() {
            std::fs::remove_file(&hold)?;
        }
        rename_over(spare, path)?;
        return Ok(());
    }
    if path.exists() {
        if hold.exists() {
            std::fs::remove_file(&hold)?;
        }
        std::fs::hard_link(path, &hold)?;
    }
    rename_over(spare, path)?;
    if hold.exists() {
        std::fs::rename(&hold, spare)?;
    }
    Ok(())
}

fn finish_open_length(file: &File) -> io::Result<()> {
    let mut file = file;
    let end = file.stream_position()?;
    file.set_len(end)
}

/// Bytes of `frames` into an already-open file, starting at offset 0.
///
/// The file's inode is kept. `set_len` to the same length does not drop
/// pages, which is what a same-length rewrite uses.
fn store_frames_in(
    file: &File,
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<(), WriteError> {
    let mut out = file;
    out.seek(SeekFrom::Start(0)).map_err(WriteError::Io)?;
    if workers < 2 {
        let mut writer = match precision {
            Some(precision) => ConFrameWriter::with_precision(file, precision),
            None => ConFrameWriter::new(file),
        }
        .canonical(canonical);
        write_group(&mut writer, frames, bind)
            .and_then(|_| writer.flush().map_err(WriteError::Io))?;
        drop(writer);
        return finish_open_length(file).map_err(WriteError::Io);
    }
    if workers >= 2 && frames.len() >= 2 {
        return store_pipeline_in(file, frames, workers, precision, canonical, bind);
    }
    if workers >= 2 && frames.len() == 1 && frames[0].atom_data.len() >= WIDE_ATOM_GRAIN {
        let mut writer = match precision {
            Some(precision) => ConFrameWriter::with_precision(Vec::<u8>::new(), precision),
            None => ConFrameWriter::new(Vec::<u8>::new()),
        }
        .canonical(canonical)
        .parallel_atoms(workers);
        writer.stream_file = Some(file.try_clone().map_err(WriteError::Io)?);
        let result = if bind {
            writer.write_frame_bound(frames[0])
        } else {
            writer.write_frame(frames[0])
        };
        drop(writer);
        result?;
        return finish_open_length(file).map_err(WriteError::Io);
    }
    let parts = formatted_parts(frames, workers, precision, canonical, bind)?;
    store_disjoint_parts(file, &parts).map_err(WriteError::Io)
}

#[inline]
fn pin_writer_worker(index: usize) {
    #[cfg(feature = "parallel")]
    crate::parser::pin_worker(index);
    #[cfg(not(feature = "parallel"))]
    let _ = index;
}

fn store_pipeline_in(
    file: &File,
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<(), WriteError> {
    if (2..=workers).contains(&frames.len()) {
        let mut parts: Vec<Result<Vec<u8>, WriteError>> = Vec::with_capacity(frames.len());
        std::thread::scope(|scope| {
            let mut guards = Vec::with_capacity(frames.len());
            for (index, frame) in frames.iter().enumerate() {
                guards.push(scope.spawn(move || {
                    pin_writer_worker(index);
                    format_group_bytes(std::slice::from_ref(frame), 1, precision, canonical, bind)
                }));
            }
            for guard in guards {
                parts.push(match guard.join() {
                    Ok(part) => part,
                    Err(_) => Err(WriteError::Io(io::Error::other("frame formatter panicked"))),
                });
            }
        });
        let mut formatted = Vec::with_capacity(parts.len());
        for part in parts {
            formatted.push(part?);
        }
        return store_disjoint_parts(file, &formatted).map_err(WriteError::Io);
    }
    let heavy = direct_slice_write(
        workers,
        frame_byte_weight(frames[0]).saturating_mul(frames.len()),
    );
    if heavy
        && let Some(lengths) = cached_packed_lengths(frames, workers, precision, canonical, bind)
    {
        match place_packed(file, frames, &lengths, workers, precision, canonical, bind) {
            Err(err) if is_packed_drift(&err) => invalidate_packed_lengths(),
            result => return result,
        }
    }
    let mut out = file;
    out.seek(SeekFrom::Start(0)).map_err(WriteError::Io)?;
    pipe_groups(file, frames, workers, precision, canonical, bind)?;
    finish_open_length(file).map_err(WriteError::Io)
}

/// Format groups of frames on `workers` threads and write them in order here.
fn pipe_groups(
    mut file: &File,
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<(), WriteError> {
    // Several groups per worker so the first one finishes early and the
    // copy overlaps the rest. Uniform frames skip the weight scan;
    // a mixed trajectory is packed by byte weight.
    let groups = workers.saturating_mul(4).max(workers);
    let ranges = group_frame_ranges(frames, groups);
    let pieces: Vec<&[&ConFrame]> = ranges
        .iter()
        .map(|&(start, end)| &frames[start..end])
        .collect();
    let format_threads = pipeline_format_threads(workers).min(pieces.len().max(1));
    // Depth 2 keeps the copy on the caller's core. A deep queue lets
    // every group finish first and the copy becomes a second pass.
    let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, Result<Vec<u8>, WriteError>)>(2);
    let next_job = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..format_threads {
            let tx = tx.clone();
            let pieces = &pieces;
            let next_job = &next_job;
            scope.spawn(move || {
                loop {
                    let index = next_job.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if index >= pieces.len() {
                        break;
                    }
                    let message = format_group_bytes(pieces[index], 1, precision, canonical, bind);
                    if tx.send((index, message)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        // Dropped on an early return, which ends a formatter blocked in `send`.
        let rx = rx;
        let mut next = 0usize;
        let mut pending = BTreeMap::<usize, Vec<u8>>::new();
        while next < pieces.len() {
            let (index, part) = rx
                .recv()
                .map_err(|err| WriteError::Io(io::Error::other(err.to_string())))?;
            pending.insert(index, part?);
            while let Some(part) = pending.remove(&next) {
                file.write_all(&part).map_err(WriteError::Io)?;
                next += 1;
            }
        }
        file.flush().map_err(WriteError::Io)
    })
}

/// Rewrite `path` with `frames` for a workload that keeps this trajectory name.
///
/// The new bytes are written into `path` with the suffix `.rewrite`. That
/// spare is a second file of the same length, so a kept spare doubles the
/// disk the trajectory occupies. `rename` publishes the spare only after
/// the write returns. Until then `path` is still the previous complete
/// file, including when the process is killed. `keep_spare` parks the
/// previous inode at `.rewrite` for the next call. Passing `false` removes
/// that spare after the rename. A different length allocates the extra
/// pages. The fresh-file writer is [`write_frame_refs_to_path`].
pub fn rewrite_frame_refs_to_path(
    path: &std::path::Path,
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
    keep_spare: bool,
) -> Result<(), WriteError> {
    check_frames_cell_finite(frames)?;
    fill_spare(path, keep_spare, WriteError::Io, |file| {
        store_frames_in(file, frames, workers, precision, canonical, bind)
    })
}

/// [`write_frames_to_vec_with_threads`] over borrowed frames.
///
/// A `read_con` result can be written without cloning the trajectory.
pub fn write_frame_refs_with_threads(
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
) -> Result<Vec<u8>, WriteError> {
    check_frames_cell_finite(frames)?;
    let mut parts = formatted_parts(frames, workers, precision, canonical, false)?;
    // One wide frame is already one buffer. Copying it into a second
    // allocation was a serial memcpy of the whole text on the timing path.
    if parts.len() == 1 {
        return Ok(parts.pop().unwrap_or_default());
    }
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(&part);
    }
    Ok(out)
}

/// Format `frames` the way [`write_frame_refs_to_path`] does, and stop
/// before the file exists.
///
/// The pieces are the writer's groups, not one buffer for the whole
/// trajectory. Eight workers on a long run get one buffer per worker,
/// the same bytes that worker would format into its mapping. Two and
/// four workers get the pipeline's groups. One worker gets the serial
/// formatter's buffer. Concatenating the pieces matches the file.
pub fn format_frame_refs_unstored(
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<Vec<Vec<u8>>, WriteError> {
    if frames.is_empty() {
        return Ok(Vec::new());
    }
    check_frames_cell_finite(frames)?;
    if workers < 2 || frames.len() < 2 {
        return Ok(vec![format_group_bytes(
            frames,
            workers.max(1),
            precision,
            canonical,
            bind,
        )?]);
    }
    if (2..=workers).contains(&frames.len()) {
        return format_frames_apart(frames, precision, canonical, bind);
    }
    let heavy = direct_slice_write(
        workers,
        frame_byte_weight(frames[0]).saturating_mul(frames.len()),
    );
    if heavy
        && let Some(lengths) = cached_packed_lengths(frames, workers, precision, canonical, bind)
    {
        match format_packed_buffers(frames, &lengths, workers, precision, canonical, bind) {
            Err(err) if is_packed_drift(&err) => invalidate_packed_lengths(),
            result => return result,
        }
    }
    format_pipeline_groups(frames, workers, precision, canonical, bind)
}

/// One buffer per frame, the same split the file writer uses when there
/// is a worker for every frame.
fn format_frames_apart(
    frames: &[&ConFrame],
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<Vec<Vec<u8>>, WriteError> {
    let mut parts: Vec<Result<Vec<u8>, WriteError>> = Vec::with_capacity(frames.len());
    std::thread::scope(|scope| {
        let mut guards = Vec::with_capacity(frames.len());
        for (index, frame) in frames.iter().enumerate() {
            guards.push(scope.spawn(move || {
                pin_writer_worker(index);
                format_group_bytes(std::slice::from_ref(frame), 1, precision, canonical, bind)
            }));
        }
        for guard in guards {
            parts.push(match guard.join() {
                Ok(part) => part,
                Err(_) => Err(WriteError::Io(io::Error::other("frame formatter panicked"))),
            });
        }
    });
    parts.into_iter().collect()
}

/// One exact-sized buffer per worker. The span is the mapping that
/// worker would fill, and the bytes are formatted in place.
fn format_packed_buffers(
    frames: &[&ConFrame],
    lengths: &[usize],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<Vec<Vec<u8>>, WriteError> {
    let ranges = pack_frames_by_weight(lengths, workers);
    let mut prefix = vec![0usize; lengths.len() + 1];
    for (index, len) in lengths.iter().enumerate() {
        prefix[index + 1] = prefix[index] + len;
    }
    if cfg!(miri) {
        let mut parts = Vec::with_capacity(ranges.len());
        for &(start, end) in &ranges {
            let part = format_group_bytes(&frames[start..end], 1, precision, canonical, bind)?;
            if part.len() != prefix[end] - prefix[start] {
                return Err(packed_drift());
            }
            parts.push(part);
        }
        return Ok(parts);
    }
    let mut parts: Vec<Result<Vec<u8>, WriteError>> = Vec::with_capacity(ranges.len());
    std::thread::scope(|scope| {
        let mut guards = Vec::with_capacity(ranges.len());
        for (thread, &(start, end)) in ranges.iter().enumerate() {
            let span = prefix[end] - prefix[start];
            let piece = &frames[start..end];
            guards.push(scope.spawn(move || -> Result<Vec<u8>, WriteError> {
                pin_writer_worker(thread);
                if span == 0 {
                    return Ok(Vec::new());
                }
                let mut buf = vec![0u8; span];
                format_group_into(piece, &mut buf, precision, canonical, bind)?;
                Ok(buf)
            }));
        }
        for guard in guards {
            parts.push(match guard.join() {
                Ok(part) => part,
                Err(_) => Err(WriteError::Io(io::Error::other("frame formatter panicked"))),
            });
        }
    });
    parts.into_iter().collect()
}

/// The pipeline's groups, formatted and not written.
fn format_pipeline_groups(
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<Vec<Vec<u8>>, WriteError> {
    let groups = workers.saturating_mul(4).max(workers);
    let ranges = group_frame_ranges(frames, groups);
    let pieces: Vec<&[&ConFrame]> = ranges
        .iter()
        .map(|&(start, end)| &frames[start..end])
        .collect();
    let format_threads = pipeline_format_threads(workers).min(pieces.len().max(1));
    let next_job = std::sync::atomic::AtomicUsize::new(0);
    let mut slots: Vec<Option<Result<Vec<u8>, WriteError>>> =
        (0..pieces.len()).map(|_| None).collect();
    std::thread::scope(|scope| {
        let mut guards = Vec::with_capacity(format_threads);
        for _ in 0..format_threads {
            let pieces = &pieces;
            let next_job = &next_job;
            guards.push(scope.spawn(move || {
                let mut local = Vec::new();
                loop {
                    let index = next_job.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if index >= pieces.len() {
                        break;
                    }
                    local.push((
                        index,
                        format_group_bytes(pieces[index], 1, precision, canonical, bind),
                    ));
                }
                local
            }));
        }
        for guard in guards {
            let local = match guard.join() {
                Ok(local) => local,
                Err(_) => {
                    return;
                }
            };
            for (index, part) in local {
                slots[index] = Some(part);
            }
        }
    });
    let mut out = Vec::with_capacity(slots.len());
    for slot in slots {
        let Some(part) = slot else {
            return Err(WriteError::Io(io::Error::other("frame formatter panicked")));
        };
        out.push(part?);
    }
    Ok(out)
}

/// Byte weight of one frame: atom lines, counting each extra section.
///
/// A velocity frame is about twice a coordinate frame of the same
/// atoms. Splitting on frame counts glues that heavy frame to a light
/// neighbour and leaves the other workers short.
pub(crate) fn frame_byte_weight(frame: &ConFrame) -> usize {
    let atoms = frame.atom_data.len().max(1);
    // Declared sections are the line blocks. Absent SoA columns are a
    // null check. Walking every atom for a coordinate-only frame was a
    // pointer chase per frame, about 5 ms on a 100 000-frame write.
    if !frame.header.sections.is_empty() {
        return atoms.saturating_mul(1 + frame.header.sections.len());
    }
    let mut blocks = 1usize;
    if frame.velocities.is_present() {
        blocks += 1;
    }
    if frame.forces.is_present() {
        blocks += 1;
    }
    if frame.atom_energies.is_present() {
        blocks += 1;
    }
    if frame.charges.is_present() {
        blocks += 1;
    }
    if frame.spins.is_present() {
        blocks += 1;
    }
    if frame.magmoms.is_present() {
        blocks += 1;
    }
    if frame.displacements.is_present() {
        blocks += 1;
    }
    if frame.spreads.is_present() {
        blocks += 1;
    }
    if blocks == 1
        && let Some(atom) = frame.atom_data.first()
    {
        if atom.has_velocity() {
            blocks += 1;
        }
        if atom.has_forces() {
            blocks += 1;
        }
        if atom.has_energy() {
            blocks += 1;
        }
        if atom.has_charge() {
            blocks += 1;
        }
        if atom.has_spin() {
            blocks += 1;
        }
        if atom.has_magmom() {
            blocks += 1;
        }
        if atom.has_displacement() {
            blocks += 1;
        }
        if atom.has_spread() {
            blocks += 1;
        }
    }
    atoms.saturating_mul(blocks)
}

fn equal_frame_ranges(n: usize, groups: usize) -> Vec<(usize, usize)> {
    let groups = groups.max(1).min(n.max(1));
    let mut out = Vec::with_capacity(groups);
    if n == 0 {
        return out;
    }
    for group in 0..groups {
        let start = group * n / groups;
        let end = (group + 1) * n / groups;
        if start < end {
            out.push((start, end));
        }
    }
    out
}

/// Equal slices when sampled frames share a weight. A mixed file is
/// packed from every frame's byte weight.
///
/// Walking every frame of a uniform 100 000-frame trajectory before
/// formatting it cost several milliseconds on the 8-thread write, and
/// the equal split is the same one the weights would have produced.
pub(crate) fn group_frame_ranges(frames: &[&ConFrame], groups: usize) -> Vec<(usize, usize)> {
    let n = frames.len();
    if n == 0 {
        return Vec::new();
    }
    let groups = groups.max(1).min(n);
    if n == 1 || !sampled_weights_vary(frames) {
        return equal_frame_ranges(n, groups);
    }
    let weights: Vec<usize> = frames
        .iter()
        .map(|frame| frame_byte_weight(frame))
        .collect();
    pack_frames_by_weight(&weights, groups)
}

fn sampled_weights_vary(frames: &[&ConFrame]) -> bool {
    let anchor = frame_byte_weight(frames[0]);
    let last = frames.len() - 1;
    let samples = 16.min(frames.len());
    for i in 0..samples {
        let index = if samples == 1 {
            0
        } else {
            i * last / (samples - 1)
        };
        if frame_byte_weight(frames[index]) != anchor {
            return true;
        }
    }
    false
}

/// Contiguous groups whose weights are as equal as a frame boundary allows.
///
/// `workers` groups when there are at least that many frames. A frame
/// heavier than the mean stands in its own group instead of sharing one
/// with the light frames an equal count would pair it with.
pub(crate) fn pack_frames_by_weight(weights: &[usize], workers: usize) -> Vec<(usize, usize)> {
    let n = weights.len();
    if n == 0 {
        return Vec::new();
    }
    let workers = workers.max(1).min(n);
    let mut prefix = vec![0u64; n + 1];
    for (i, weight) in weights.iter().enumerate() {
        prefix[i + 1] = prefix[i] + (*weight as u64).max(1);
    }
    let total = prefix[n];
    let mut out = Vec::with_capacity(workers);
    let mut start = 0usize;
    for worker in 0..workers {
        let end = if worker + 1 == workers {
            n
        } else {
            let target = ((worker as u64 + 1) * total) / workers as u64;
            let latest = n - (workers - worker - 1);
            let mut end = start + 1;
            while end < latest && prefix[end] < target {
                end += 1;
            }
            end
        };
        out.push((start, end));
        start = end;
    }
    out
}

/// How many threads format frame groups.
///
/// Every worker formats. The bytes are placed afterwards, each at its
/// own offset, so the caller does not copy the file on one thread.
pub(crate) fn pipeline_format_threads(workers: usize) -> usize {
    workers.max(1)
}

/// Eight workers on a long trajectory format into the file itself.
/// One writer stays on the serial formatter. Two and four keep the
/// overlapped copy, which is the faster of the two at those widths.
pub(crate) fn direct_slice_write(workers: usize, total_weight: usize) -> bool {
    workers >= 8 && total_weight >= 3_000_000
}

/// Box numbers the writer emits. Lattice vectors are converted first.
fn written_box(frame: &ConFrame) -> ([f64; 3], [f64; 3]) {
    match frame.header.lattice_vectors() {
        Some(vecs) => crate::types::lengths_and_angles(vecs),
        None => (frame.header.boxl, frame.header.angles),
    }
}

/// Refuses, before any byte is formatted or file created, a frame whose
/// written cell is NaN or infinite. The error names the frame by its index in
/// `frames`, which the formatting workers of a parallel write cannot know.
///
/// A frame with a finite header cell passes on six comparisons. Only a frame
/// without one reads its lattice vectors, which decide the written cell.
pub(crate) fn check_frames_cell_finite(frames: &[&ConFrame]) -> Result<(), WriteError> {
    for (index, frame) in frames.iter().enumerate() {
        if frame.header.check_cell_finite().is_ok() {
            continue;
        }
        let (boxl, angles) = written_box(frame);
        crate::types::check_cell_finite(&boxl, "boxl", &angles, "angles")
            .map_err(|error| WriteError::Format(error.in_frame(index as u64)))?;
    }
    Ok(())
}

fn add_widths(sum: &mut usize, values: &[f64]) {
    *sum += sum_spelling_widths(values);
}

/// Width of `n/10_000` for `n` in `0..=1_000_000` (magnitudes up to 100).
/// Built once; the timed samples do not pay for it.
fn milli_width_table() -> &'static [u8] {
    const N: usize = 1_000_001;
    static TABLE: std::sync::OnceLock<Box<[u8]>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = vec![0u8; N].into_boxed_slice();
        for n in 0..N {
            table[n] = spell_width((n as f64) / 10_000.0) as u8;
        }
        table
    })
}

fn spell_width(value: f64) -> usize {
    if !value.is_finite() {
        return ryu::Buffer::new().format(value).len();
    }
    if let Some((_, n)) = encode_fixed_decimal_into(value) {
        return n;
    }
    let mut tmp = [0u8; 24];
    unsafe { ryu::raw::format64(value, tmp.as_mut_ptr()) }
}

/// Sum of round-trip widths. Exact multiples of 1e-4 up to 100 use a table.
fn sum_spelling_widths(values: &[f64]) -> usize {
    let table = milli_width_table();
    let mut sum = 0usize;
    for &value in values {
        let bits = value.to_bits();
        let neg = bits >> 63 != 0;
        let mag = f64::from_bits(bits & !(1u64 << 63));
        let scaled = mag * 10_000.0;
        let nearest = scaled.round();
        if nearest <= 1_000_000.0 {
            let n = nearest as usize;
            if ((n as f64) / 10_000.0).to_bits() == mag.to_bits() {
                sum += table[n] as usize + usize::from(neg);
                continue;
            }
        }
        sum += spell_width(value);
    }
    sum
}

/// Floats the writer emits for `frame`, excluding the header text around them.
///
/// `None` when the frame has no `(x, y, z)` row per atom, which the
/// buffered path reports as an error.
fn packed_float_widths(frame: &ConFrame) -> Option<usize> {
    let mut sum = 0usize;
    let (boxl, angles) = written_box(frame);
    add_widths(&mut sum, &boxl);
    add_widths(&mut sum, &angles);
    add_widths(&mut sum, &frame.header.masses_per_type);
    // The positions column may have been moved into a slab. `frame_coords`
    // borrows that row; `xyz_at` would only see the empty column.
    let coords = frame_coords(frame).ok()?;
    for index in 0..frame.atom_data.len() {
        let at = index * 3;
        sum += round_trip_width(coords[at]);
        sum += round_trip_width(coords[at + 1]);
        sum += round_trip_width(coords[at + 2]);
    }
    sum += optional_rows_width(frame.velocities.is_present().then(|| &*frame.velocities));
    sum += optional_rows_width(frame.forces.is_present().then(|| &*frame.forces));
    sum += optional_rows_width(frame.magmoms.is_present().then(|| &*frame.magmoms));
    sum += optional_rows_width(
        frame
            .displacements
            .is_present()
            .then(|| &*frame.displacements),
    );
    sum += optional_rows_width(frame.spreads.is_present().then(|| &*frame.spreads));
    sum += optional_column_width(
        frame
            .atom_energies
            .is_present()
            .then(|| &*frame.atom_energies),
    );
    sum += optional_column_width(frame.charges.is_present().then(|| &*frame.charges));
    sum += optional_column_width(frame.spins.is_present().then(|| &*frame.spins));
    // A section stored only on the atom tail is still emitted. The column
    // path above already counted a present column, so this adds only the
    // private values. Missing atoms are written as zero, and those zeros
    // have a width too.
    let flags = frame.section_flags();
    if !frame.velocities.is_present() && flags[0] {
        for atom in &frame.atom_data {
            let [x, y, z] = atom.velocity().unwrap_or([0.0; 3]);
            sum += round_trip_width(x) + round_trip_width(y) + round_trip_width(z);
        }
    }
    if !frame.forces.is_present() && flags[1] {
        for atom in &frame.atom_data {
            let [x, y, z] = atom.force().unwrap_or([0.0; 3]);
            sum += round_trip_width(x) + round_trip_width(y) + round_trip_width(z);
        }
    }
    if !frame.atom_energies.is_present() && flags[2] {
        for atom in &frame.atom_data {
            sum += round_trip_width(atom.energy().unwrap_or(0.0));
        }
    }
    if !frame.charges.is_present() && flags[3] {
        for atom in &frame.atom_data {
            sum += round_trip_width(atom.charge().unwrap_or(0.0));
        }
    }
    if !frame.spins.is_present() && flags[4] {
        for atom in &frame.atom_data {
            sum += round_trip_width(atom.spin().unwrap_or(0.0));
        }
    }
    if !frame.magmoms.is_present() && flags[5] {
        for atom in &frame.atom_data {
            let [x, y, z] = atom.magmom().unwrap_or([0.0; 3]);
            sum += round_trip_width(x) + round_trip_width(y) + round_trip_width(z);
        }
    }
    if !frame.displacements.is_present() && flags[6] {
        for atom in &frame.atom_data {
            let [x, y, z] = atom.displacement().unwrap_or([0.0; 3]);
            sum += round_trip_width(x) + round_trip_width(y) + round_trip_width(z);
        }
    }
    if !frame.spreads.is_present() && flags[7] {
        for atom in &frame.atom_data {
            let [x, y, z] = atom.spread().unwrap_or([0.0; 3]);
            sum += round_trip_width(x) + round_trip_width(y) + round_trip_width(z);
        }
    }
    Some(sum)
}

fn optional_rows_width(storage: Option<&crate::storage_dtype::Array2Storage>) -> usize {
    let Some(storage) = storage else {
        return 0;
    };
    let Some(values) = storage.f64_slice() else {
        return 0;
    };
    let mut sum = 0usize;
    add_widths(&mut sum, values);
    sum
}

fn optional_column_width(storage: Option<&crate::storage_dtype::Array1Storage>) -> usize {
    let Some(storage) = storage else {
        return 0;
    };
    let Some(values) = storage.f64_slice() else {
        return 0;
    };
    let mut sum = 0usize;
    add_widths(&mut sum, values);
    sum
}

/// Non-float text matches `reference`, so one formatted frame prices it.
fn same_packed_shape(reference: &ConFrame, reference_flags: [bool; 8], frame: &ConFrame) -> bool {
    if frame.atom_data.len() != reference.atom_data.len()
        || frame.atom_data.is_empty()
        || frame.header.spec_version != reference.header.spec_version
        || frame.header.natm_types != reference.header.natm_types
        || frame.header.natms_per_type != reference.header.natms_per_type
        || frame.header.masses_per_type.len() != reference.header.masses_per_type.len()
        || frame.header.prebox_header.user != reference.header.prebox_header.user
        || frame.header.prebox_header.metadata_line()
            != reference.header.prebox_header.metadata_line()
        || frame.header.postbox_header != reference.header.postbox_header
        || frame.section_flags() != reference_flags
        || !ids_are_dense(&frame.atom_data, 1)
    {
        return false;
    }
    let mut offset = 0usize;
    for &count in &frame.header.natms_per_type {
        if frame.atom_data[offset].symbol != reference.atom_data[offset].symbol {
            return false;
        }
        offset += count;
    }
    true
}

/// Exact byte length of every frame when they share one text skeleton.
///
/// The skeleton is priced by formatting the first frame. Every other
/// length is that price plus the change in float spellings. `None`
/// means the skeleton differs or a checked frame did not match, and the
/// caller formats into buffers instead.
fn packed_frame_lengths(
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Option<Vec<usize>> {
    // Fixed decimals and a one-frame write keep the buffered path.
    if precision.is_some() || frames.len() < 2 {
        return None;
    }
    let reference = frames[0];
    if reference.atom_data.is_empty() || !ids_are_dense(&reference.atom_data, 1) {
        return None;
    }
    let reference_flags = reference.section_flags();
    let workers = workers.max(1).min(frames.len());
    let shape_ok = std::thread::scope(|scope| {
        let mut guards = Vec::with_capacity(workers);
        for thread in 0..workers {
            let start = thread * frames.len() / workers;
            let end = (thread + 1) * frames.len() / workers;
            guards.push(scope.spawn(move || {
                frames[start..end]
                    .iter()
                    .all(|frame| same_packed_shape(reference, reference_flags, frame))
            }));
        }
        guards
            .into_iter()
            .all(|guard| guard.join().unwrap_or(false))
    });
    if !shape_ok {
        return None;
    }
    let widths = std::thread::scope(|scope| {
        let mut guards = Vec::with_capacity(workers);
        for thread in 0..workers {
            let start = thread * frames.len() / workers;
            let end = (thread + 1) * frames.len() / workers;
            guards.push(scope.spawn(move || {
                #[cfg(feature = "parallel")]
                crate::parser::pin_worker(thread);
                frames[start..end]
                    .iter()
                    .map(|frame| packed_float_widths(frame))
                    .collect::<Option<Vec<_>>>()
            }));
        }
        let mut widths = Vec::with_capacity(frames.len());
        for guard in guards {
            widths.extend(guard.join().ok().flatten()?);
        }
        Some(widths)
    })?;
    if widths.len() != frames.len() {
        return None;
    }
    let sample = format_group_bytes(
        std::slice::from_ref(&reference),
        1,
        precision,
        canonical,
        bind,
    )
    .ok()?;
    let overhead = sample.len().checked_sub(widths[0])?;
    let lengths: Vec<usize> = widths.iter().map(|width| overhead + width).collect();
    for &index in [0, frames.len() / 2, frames.len() - 1].iter() {
        let got = format_group_bytes(
            std::slice::from_ref(&frames[index]),
            1,
            precision,
            canonical,
            bind,
        )
        .ok()?
        .len();
        if got != lengths[index] {
            return None;
        }
    }
    Some(lengths)
}

const PACKED_DRIFT: &str = "packed frame length drifted";

fn packed_drift() -> WriteError {
    WriteError::Io(io::Error::other(PACKED_DRIFT))
}

/// A priced length no longer matches the text. The price is keyed by frame
/// address, and a public field store or a move out of a slot does not
/// retire it.
fn is_packed_drift(err: &WriteError) -> bool {
    matches!(err, WriteError::Io(io) if io.kind() == io::ErrorKind::Other
        && io.get_ref().is_some_and(|inner| inner.to_string() == PACKED_DRIFT))
}

/// Format `group` into `dest`, which must be exactly the length of the text.
///
/// `dest` is a bounded writer. Text longer than `dest` stops at its end and
/// shorter text leaves a tail; both are [`is_packed_drift`]. Nothing past
/// `dest` is written and its memory is never reallocated.
pub(crate) fn format_group_into(
    group: &[&ConFrame],
    dest: &mut [u8],
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<(), WriteError> {
    if dest.is_empty() {
        return Ok(());
    }
    let mut rest: &mut [u8] = dest;
    {
        let mut writer = match precision {
            Some(precision) => ConFrameWriter::with_precision(&mut rest, precision),
            None => ConFrameWriter::new(&mut rest),
        }
        .canonical(canonical);
        let result = write_group(&mut writer, group, bind)
            .and_then(|()| writer.flush().map_err(WriteError::Io));
        match result {
            Err(WriteError::Io(err)) if err.kind() == io::ErrorKind::WriteZero => {
                return Err(packed_drift());
            }
            other => other?,
        }
    }
    if !rest.is_empty() {
        return Err(packed_drift());
    }
    Ok(())
}

/// Map `len` bytes at `offset`. The caller then writes to the file if the
/// system refuses, as it can for want of address space or of map entries.
///
/// # Safety
/// No other handle shortens the file or stores into these bytes meanwhile.
pub(crate) unsafe fn map_span(file: &File, offset: u64, len: u64) -> io::Result<memmap2::MmapMut> {
    let len = usize::try_from(len).map_err(io::Error::other)?;
    // `memmap2` rounds the offset down to a page of this system.
    unsafe {
        memmap2::MmapOptions::new()
            .offset(offset)
            .len(len)
            .map_mut(file)
    }
}

/// Text one worker holds before it writes it to a file it may not map.
const PWRITE_PACKED_BYTES: usize = if cfg!(test) { 16 << 10 } else { 4 << 20 };

/// Write `group` at `offset`, a few mebibytes of whole frames at a time.
fn pwrite_packed(
    file: &File,
    group: &[&ConFrame],
    lengths: &[usize],
    mut offset: u64,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<(), WriteError> {
    let mut text = Vec::new();
    let mut start = 0;
    while start < group.len() {
        let mut end = start + 1;
        let mut len = lengths[start];
        while end < group.len() && len + lengths[end] <= PWRITE_PACKED_BYTES {
            len += lengths[end];
            end += 1;
        }
        text.resize(len, 0);
        format_group_into(&group[start..end], &mut text, precision, canonical, bind)?;
        pwrite_full(file, &text, offset).map_err(WriteError::Io)?;
        offset += len as u64;
        start = end;
    }
    Ok(())
}

/// Format each group straight into its slice of `file`.
fn place_packed(
    file: &File,
    frames: &[&ConFrame],
    lengths: &[usize],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<(), WriteError> {
    let total: u64 = lengths.iter().map(|len| *len as u64).sum();
    allocate_len(file, total).map_err(WriteError::Io)?;
    if file.metadata().map_err(WriteError::Io)?.len() > total {
        file.set_len(total).map_err(WriteError::Io)?;
    }
    if total == 0 {
        return Ok(());
    }
    let class = FsClass::of_file(file);
    let workers = if class == FsClass::Ordered {
        1
    } else {
        workers
    };
    let ranges = pack_frames_by_weight(lengths, workers);
    let mut prefix = vec![0u64; lengths.len() + 1];
    for (index, len) in lengths.iter().enumerate() {
        prefix[index + 1] = prefix[index] + *len as u64;
    }
    let maps = class.maps();
    // One mapping per worker, dropped on that worker. Tearing down a single
    // 184 MB map was a serial tail after the formatters had finished.
    std::thread::scope(|scope| {
        let mut guards = Vec::with_capacity(ranges.len());
        for (thread, &(start, end)) in ranges.iter().enumerate() {
            let offset = prefix[start];
            let span = prefix[end] - offset;
            let piece = &frames[start..end];
            guards.push(scope.spawn(move || -> Result<(), WriteError> {
                pin_writer_worker(thread);
                if span == 0 {
                    return Ok(());
                }
                // SAFETY: the bytes of this group belong to this worker, and
                // the file is not shortened while the scope runs.
                let map = maps.then(|| unsafe { map_span(file, offset, span) });
                let Some(Ok(mut map)) = map else {
                    let lengths = &lengths[start..end];
                    return pwrite_packed(file, piece, lengths, offset, precision, canonical, bind);
                };
                advise_shared_store(file, &map);
                // A reused L2 buffer plus a plain or non-temporal copy was
                // slower here than spelling straight into the fresh pages.
                format_group_into(piece, &mut map, precision, canonical, bind)?;
                drop(map);
                Ok(())
            }));
        }
        for guard in guards {
            match guard.join() {
                Ok(result) => result?,
                Err(_) => {
                    return Err(WriteError::Io(io::Error::other("frame formatter panicked")));
                }
            }
        }
        Ok(())
    })
}

/// Format frame groups on [`pipeline_format_threads`] threads, then
/// place each group at its file offset. There is no ordered `write_all`
/// of the whole text.
fn write_serial_frames(
    path: &std::path::Path,
    frames: &[&ConFrame],
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<(), WriteError> {
    // A priced trajectory is spelled straight into the fresh file. The
    // copy onto a second buffer was the gap against a writer that filled
    // the inode itself. One frame has no group price; it streams.
    if frames.len() >= 2
        && let Some(lengths) = cached_packed_lengths(frames, 1, precision, canonical, bind)
    {
        let staged = begin_unpublished(path)?;
        let result = place_packed(
            &staged.file,
            frames,
            &lengths,
            1,
            precision,
            canonical,
            bind,
        );
        match result {
            Err(err) if is_packed_drift(&err) => invalidate_packed_lengths(),
            result => return finish_unpublished(staged, path, result),
        }
    }
    let staged = begin_unpublished(path)?;
    let mut writer = match precision {
        Some(precision) => ConFrameWriter::with_precision(&staged.file, precision),
        None => ConFrameWriter::new(&staged.file),
    }
    .canonical(canonical);
    let result =
        write_group(&mut writer, frames, bind).and_then(|_| writer.flush().map_err(WriteError::Io));
    drop(writer);
    finish_unpublished(staged, path, result)
}

fn pipeline_frame_groups(
    path: &std::path::Path,
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<(), WriteError> {
    // One formatter per frame when there is a core for each. Reserving a
    // thread for the writer left two frames on two threads formatting
    // one after the other, so the pair took about twice one frame.
    if (2..=workers).contains(&frames.len()) {
        let mut parts: Vec<Result<Vec<u8>, WriteError>> = Vec::with_capacity(frames.len());
        std::thread::scope(|scope| {
            let mut guards = Vec::with_capacity(frames.len());
            for (index, frame) in frames.iter().enumerate() {
                guards.push(scope.spawn(move || {
                    pin_writer_worker(index);
                    format_group_bytes(std::slice::from_ref(frame), 1, precision, canonical, bind)
                }));
            }
            for guard in guards {
                parts.push(match guard.join() {
                    Ok(part) => part,
                    Err(_) => Err(WriteError::Io(io::Error::other("frame formatter panicked"))),
                });
            }
        });
        let mut formatted = Vec::with_capacity(parts.len());
        for part in parts {
            formatted.push(part?);
        }
        let staged = begin_unpublished(path)?;
        let result = store_disjoint_parts(&staged.file, &formatted).map_err(WriteError::Io);
        return finish_unpublished(staged, path, result);
    }
    // Eight workers fill the machine, so a repeat write formats straight
    // into the file. Fewer workers keep the overlapped copy: pricing
    // and a direct store are slower there, and one worker never prices.
    let heavy = direct_slice_write(
        workers,
        frame_byte_weight(frames[0]).saturating_mul(frames.len()),
    );
    if heavy
        && let Some(lengths) = cached_packed_lengths(frames, workers, precision, canonical, bind)
    {
        let staged = begin_unpublished(path)?;
        let result = place_packed(
            &staged.file,
            frames,
            &lengths,
            workers,
            precision,
            canonical,
            bind,
        );
        match result {
            Err(err) if is_packed_drift(&err) => invalidate_packed_lengths(),
            result => return finish_unpublished(staged, path, result),
        }
    }
    let staged = begin_unpublished(path)?;
    let result = pipe_groups(&staged.file, frames, workers, precision, canonical, bind);
    finish_unpublished(staged, path, result)
}

struct PackedCache {
    identities: std::sync::Arc<[usize]>,
    /// Frame addresses whose retirement makes this entry stale.
    ///
    /// Snapshot entries are looked up and retired by source identities;
    /// ordinary entries use the view/frame identities for both.
    retire_identities: std::sync::Arc<[usize]>,
    count: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
    generation: u64,
    lengths: Vec<usize>,
    /// Set when the lengths were priced from a coordinate snapshot.
    coords: Option<std::sync::Arc<Vec<f64>>>,
}

/// One independently synchronized packed-length cache.
///
/// Production obtains one instance per process through [`packed_lengths`].
/// Keeping the state injectable also lets protocol tests exercise invalidation
/// without observing or perturbing unrelated tests.
struct PackedLengthsCache {
    entry: std::sync::Mutex<Option<PackedCache>>,
    generation: std::sync::atomic::AtomicU64,
}

impl PackedLengthsCache {
    const fn new() -> Self {
        Self {
            entry: std::sync::Mutex::new(None),
            generation: std::sync::atomic::AtomicU64::new(1),
        }
    }

    fn invalidate(&self) {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        self.entry
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take();
    }

    fn invalidate_if(&self, frame: usize) {
        self.invalidate_any(std::iter::once(frame));
    }

    fn invalidate_any(&self, frames: impl IntoIterator<Item = usize>) {
        // Bump even while the slot is empty: a pricing operation may be in
        // flight and must not publish lengths for a frame that just died.
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        let mut entry = self.entry.lock().unwrap_or_else(|err| err.into_inner());
        let retire = entry.as_ref().is_some_and(|cached| {
            frames
                .into_iter()
                .any(|frame| cached.retire_identities.contains(&frame))
        });
        if retire {
            entry.take();
        } else if let Some(cached) = entry.as_mut() {
            // Preserve an unrelated entry while bringing it forward to the
            // generation after this retirement. This is what lets a source-
            // keyed snapshot price survive destruction of its temporary view.
            cached.generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        }
    }
}

fn packed_lengths() -> &'static PackedLengthsCache {
    static CACHE: crate::parser::PerProcess<PackedLengthsCache> = crate::parser::PerProcess::new();
    CACHE.get_or_init(PackedLengthsCache::new)
}
const MAX_PACKED_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Names the frames a coordinate snapshot was taken from.
///
/// Each snapshot puts its views at new addresses, so the address key alone
/// would price every write again. Under this key a later snapshot of the
/// same source frames reuses the lengths when its coordinates match the
/// priced ones bit for bit; nothing else in a stored frame changes without
/// a setter that retires the price.
#[cfg(feature = "python")]
pub(crate) struct PriceKey {
    pub(crate) identities: std::sync::Arc<[usize]>,
    pub(crate) view_identities: std::sync::Arc<[usize]>,
    pub(crate) coords: std::sync::Arc<Vec<f64>>,
}

#[cfg(feature = "python")]
thread_local! {
    static PRICE_KEY: std::cell::RefCell<Option<PriceKey>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `f` with `key` naming the snapshot frames it writes.
#[cfg(feature = "python")]
pub(crate) fn with_price_key<R>(key: Option<PriceKey>, f: impl FnOnce() -> R) -> R {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            PRICE_KEY.with(|slot| slot.borrow_mut().take());
        }
    }
    PRICE_KEY.with(|slot| *slot.borrow_mut() = key);
    let _clear = Clear;
    f()
}

fn frame_identities(frames: &[&ConFrame]) -> std::sync::Arc<[usize]> {
    frames
        .iter()
        .map(|frame| *frame as *const ConFrame as usize)
        .collect()
}

/// The complete source identity and coordinates for `frames`, if they are the
/// snapshot the current thread-local key names.
type SnapshotKey = (std::sync::Arc<[usize]>, std::sync::Arc<Vec<f64>>);

fn snapshot_key(frames: &[&ConFrame]) -> Option<SnapshotKey> {
    #[cfg(feature = "python")]
    {
        let views = frame_identities(frames);
        PRICE_KEY.with(|slot| {
            slot.borrow()
                .as_ref()
                .filter(|key| key.view_identities.as_ref() == views.as_ref())
                .map(|key| (key.identities.clone(), key.coords.clone()))
        })
    }
    #[cfg(not(feature = "python"))]
    {
        let _ = frames;
        None
    }
}

/// The coordinates last priced for the exact source-frame sequence, if that
/// price still stands.
#[cfg(feature = "python")]
pub(crate) fn priced_coords(identities: &[usize]) -> Option<std::sync::Arc<Vec<f64>>> {
    let packed = packed_lengths();
    let cache = packed.entry.lock().unwrap_or_else(|err| err.into_inner());
    let generation = packed.generation.load(std::sync::atomic::Ordering::Acquire);
    cache
        .as_ref()
        .filter(|hit| hit.generation == generation && hit.identities.as_ref() == identities)
        .and_then(|hit| hit.coords.clone())
}

fn same_bits(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len()
        && unsafe {
            std::slice::from_raw_parts(a.as_ptr().cast::<u8>(), std::mem::size_of_val(a))
                == std::slice::from_raw_parts(b.as_ptr().cast::<u8>(), std::mem::size_of_val(b))
        }
}

/// A coordinate edit changes the spelled length. The next write prices again.
pub(crate) fn invalidate_packed_lengths() {
    packed_lengths().invalidate();
}

/// Dropping any frame named by the full cache key retires that price.
/// A later allocation at the same address must not reuse it.
pub(crate) fn invalidate_packed_lengths_if(frame: usize) {
    packed_lengths().invalidate_if(frame);
}

/// Retire temporary snapshot views with one generation change and one lock.
///
/// Source-keyed entries survive because their retirement identities differ
/// from every temporary view address.
#[cfg(feature = "python")]
pub(crate) fn invalidate_packed_lengths_if_any(frames: impl IntoIterator<Item = usize>) {
    packed_lengths().invalidate_any(frames);
}

pub(crate) fn cached_packed_lengths(
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Option<Vec<usize>> {
    cached_packed_lengths_in(
        packed_lengths(),
        frames,
        workers,
        precision,
        canonical,
        bind,
    )
}

fn cached_packed_lengths_in(
    packed: &PackedLengthsCache,
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Option<Vec<usize>> {
    let snapshot = snapshot_key(frames);
    let (identities, retire_identities, coords) = match snapshot {
        Some((identities, coords)) => (identities.clone(), identities, Some(coords)),
        None => {
            frames.last()?;
            let identities = frame_identities(frames);
            (identities.clone(), identities, None)
        }
    };
    let count = frames.len();
    let cache = packed.entry.lock().unwrap_or_else(|err| err.into_inner());
    let generation = packed.generation.load(std::sync::atomic::Ordering::Acquire);
    let hit = cache
        .as_ref()
        .filter(|hit| {
            hit.generation == generation
                && hit.identities.as_ref() == identities.as_ref()
                && hit.count == count
                && hit.precision == precision
                && hit.canonical == canonical
                && hit.bind == bind
                && hit.coords.is_some() == coords.is_some()
        })
        .map(|hit| (hit.lengths.clone(), hit.coords.clone()));
    drop(cache);
    if let Some((lengths, priced)) = hit {
        let same = match (&priced, &coords) {
            (Some(priced), Some(coords)) => {
                std::sync::Arc::ptr_eq(priced, coords) || same_bits(priced, coords)
            }
            _ => true,
        };
        if same {
            return Some(lengths);
        }
    }
    let generation_before = packed.generation.load(std::sync::atomic::Ordering::Acquire);
    let lengths = packed_frame_lengths(frames, workers, precision, canonical, bind)?;
    let coords_bytes = coords
        .as_ref()
        .map_or(0, |buf| std::mem::size_of_val(buf.as_slice()));
    let cache_bytes = coords_bytes
        .saturating_add(std::mem::size_of_val(lengths.as_slice()))
        .saturating_add(std::mem::size_of_val(identities.as_ref()))
        .saturating_add(if std::sync::Arc::ptr_eq(&identities, &retire_identities) {
            0
        } else {
            std::mem::size_of_val(retire_identities.as_ref())
        });
    let mut cache = packed.entry.lock().unwrap_or_else(|err| err.into_inner());
    let generation_after = packed.generation.load(std::sync::atomic::Ordering::Acquire);
    if generation_before == generation_after && cache_bytes <= MAX_PACKED_CACHE_BYTES {
        *cache = Some(PackedCache {
            identities,
            retire_identities,
            count,
            precision,
            canonical,
            bind,
            generation: generation_after,
            lengths: lengths.clone(),
            coords,
        });
    } else if generation_before == generation_after {
        cache.take();
    }
    Some(lengths)
}

/// Place `parts` at their prefix-sum offsets. On tmpfs each part is
/// copied into one shared mapping. Elsewhere each part is a `pwrite`.
/// The ranges do not overlap, so the stores do not share a byte.
fn store_disjoint_parts(file: &File, parts: &[Vec<u8>]) -> io::Result<()> {
    let mut offsets = Vec::with_capacity(parts.len());
    let mut total = 0u64;
    for part in parts {
        offsets.push(total);
        total += part.len() as u64;
    }
    allocate_len(file, total)?;
    if file.metadata()?.len() > total {
        file.set_len(total)?;
    }
    if total == 0 {
        return Ok(());
    }
    let class = FsClass::of_file(file);
    // SAFETY: the file has `total` bytes and only this call writes them.
    if class == FsClass::Tmpfs
        && let Ok(map) = unsafe { map_span(file, 0, total) }
    {
        store_mapped_parts(map, parts, &offsets);
        return Ok(());
    }
    let slices: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    pwrite_parts(file, class, &slices)
}

fn store_mapped_parts(mut map: memmap2::MmapMut, parts: &[Vec<u8>], offsets: &[u64]) {
    let base = map.as_mut_ptr() as usize;
    std::thread::scope(|scope| {
        for (part, at) in parts.iter().zip(offsets) {
            let src = part.as_ptr() as usize;
            let len = part.len();
            let dest = base + *at as usize;
            scope.spawn(move || {
                if len == 0 {
                    return;
                }
                // SAFETY: `dest` is inside `map`, the ranges do not
                // overlap, and `map` outlives this scope.
                unsafe {
                    std::ptr::copy_nonoverlapping(src as *const u8, dest as *mut u8, len);
                }
            });
        }
    });
}

fn write_group<W: Write>(
    writer: &mut ConFrameWriter<W>,
    group: &[&ConFrame],
    bind: bool,
) -> Result<(), WriteError> {
    if bind {
        for frame in group {
            writer.write_frame_bound(frame)?;
        }
        return Ok(());
    }
    writer.extend(group.iter().copied())
}

fn loose_frame_bytes(frame: &ConFrame) -> usize {
    let mut blocks = 1usize;
    for present in frame.section_flags() {
        if present {
            blocks += 1;
        }
    }
    256 + frame
        .atom_data
        .len()
        .saturating_mul(64)
        .saturating_mul(blocks)
}

fn format_group_bytes(
    group: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<Vec<u8>, WriteError> {
    let mut buffer = Vec::new();
    let mut writer = match precision {
        Some(precision) => ConFrameWriter::with_precision(&mut buffer, precision),
        None => ConFrameWriter::new(&mut buffer),
    }
    .canonical(canonical)
    .retain_scratch(true);
    if workers >= 2 {
        writer = writer.parallel_atoms(workers);
    }
    // One frame's reserve, repeated, copies the whole group each time it
    // doubles. Size the scratch for every frame before the first byte.
    let need: usize = group.iter().map(|frame| loose_frame_bytes(frame)).sum();
    writer.scratch.reserve(need);
    write_group(&mut writer, group, bind)?;
    Ok(std::mem::take(&mut writer.scratch))
}

fn formatted_parts(
    frames: &[&ConFrame],
    workers: usize,
    precision: Option<usize>,
    canonical: bool,
    bind: bool,
) -> Result<Vec<Vec<u8>>, WriteError> {
    let wide = frames.len() == 1 && frames[0].atom_data.len() >= WIDE_ATOM_GRAIN;
    if workers < 2 || (frames.len() < 2 && !wide) {
        return Ok(vec![format_group_bytes(
            frames, 1, precision, canonical, bind,
        )?]);
    }
    if wide {
        return Ok(vec![format_group_bytes(
            frames, workers, precision, canonical, bind,
        )?]);
    }
    #[cfg(feature = "parallel")]
    {
        let chunk = frames.len().div_ceil(workers).max(1);
        crate::parser::on_pool(workers, || {
            use rayon::prelude::*;
            frames
                .par_chunks(chunk)
                .map(|group| format_group_bytes(group, 1, precision, canonical, bind))
                .collect()
        })
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = workers;
        Ok(vec![format_group_bytes(
            frames, 1, precision, canonical, bind,
        )?])
    }
}

pub(crate) fn pwrite_borrowed(file: &File, parts: &[&[u8]]) -> io::Result<()> {
    file.set_len(parts.iter().map(|part| part.len() as u64).sum())?;
    pwrite_parts(file, FsClass::of_file(file), parts)
}

/// Write `parts` one after the other in the file, each on its own thread if
/// `class` allows that.
fn pwrite_parts(file: &File, class: FsClass, parts: &[&[u8]]) -> io::Result<()> {
    if class == FsClass::Ordered {
        return write_slices_at(file, parts);
    }
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        let mut at = 0u64;
        for part in parts {
            handles.push(scope.spawn(move || pwrite_full(file, part, at)));
            at += part.len() as u64;
        }
        for handle in handles {
            handle
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("pwrite worker")))?;
        }
        Ok(())
    })
}

/// Store all of `buf` at `offset`. The cursor of a Unix file does not move.
pub(crate) fn pwrite_full(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    #[cfg(all(test, unix))]
    note_pwrite(file, offset);
    // Miri has no positioned write.
    #[cfg(any(miri, not(any(unix, windows))))]
    {
        let mut out = file;
        out.seek(SeekFrom::Start(offset))?;
        out.write_all(buf)
    }
    #[cfg(all(unix, not(miri)))]
    {
        std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
    }
    #[cfg(all(windows, not(miri)))]
    {
        use std::os::windows::fs::FileExt;
        write_all_with(buf, offset, |rest, at| file.seek_write(rest, at))
    }
}

/// Device and inode, offset, and thread of a [`pwrite_full`].
#[cfg(all(test, unix))]
type Pwrite = ((u64, u64), u64, std::thread::ThreadId);
#[cfg(all(test, unix))]
static PWRITES: std::sync::Mutex<Vec<Pwrite>> = std::sync::Mutex::new(Vec::new());

#[cfg(all(test, unix))]
fn note_pwrite(file: &File, offset: u64) {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().unwrap();
    let thread = std::thread::current().id();
    let note = ((meta.dev(), meta.ino()), offset, thread);
    PWRITES.lock().unwrap().push(note);
}

/// Repeat a positioned `write` until all of `buf` is stored. Windows has no
/// `write_all_at`.
#[cfg(any(windows, test))]
fn write_all_with(
    buf: &[u8],
    offset: u64,
    write: impl Fn(&[u8], u64) -> io::Result<usize>,
) -> io::Result<()> {
    let mut at = 0;
    while at < buf.len() {
        match write(&buf[at..], offset + at as u64) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => at += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Serializes `frames` to a CON string. No file is created.
///
/// The bytes match [`ConFrameWriter::from_path`] writing the same frames.
pub fn write_frames_to_string(frames: &[ConFrame]) -> Result<String, WriteError> {
    let bytes = write_frames_to_vec(frames)?;
    String::from_utf8(bytes).map_err(|err| {
        WriteError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            err.utf8_error().to_string(),
        ))
    })
}

// Gzip-compressed writer constructors.
impl ConFrameWriter<flate2::write::GzEncoder<File>> {
    /// Creates a gzip-compressed writer for the given path.
    pub fn from_path_gzip<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let encoder = crate::compression::gzip_writer(path.as_ref())?;
        Ok(Self::new(encoder))
    }

    /// Creates a gzip-compressed writer with custom precision.
    pub fn from_path_gzip_with_precision<P: AsRef<Path>>(
        path: P,
        precision: usize,
    ) -> io::Result<Self> {
        let encoder = crate::compression::gzip_writer(path.as_ref())?;
        Ok(Self::with_precision(encoder, precision))
    }
}

// Zstd-compressed writer constructors. Available only with the `zstd`
// Cargo feature.
#[cfg(feature = "zstd")]
impl ConFrameWriter<zstd::stream::write::AutoFinishEncoder<'static, File>> {
    /// Creates a zstd-compressed writer for the given path.
    pub fn from_path_zstd<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let encoder = crate::compression::zstd_writer(path.as_ref())?;
        Ok(Self::new(encoder))
    }

    /// Creates a zstd-compressed writer with custom precision.
    pub fn from_path_zstd_with_precision<P: AsRef<Path>>(
        path: P,
        precision: usize,
    ) -> io::Result<Self> {
        let encoder = crate::compression::zstd_writer(path.as_ref())?;
        Ok(Self::with_precision(encoder, precision))
    }
}

#[cfg(test)]
mod float_format_tests {
    use super::{encode_fixed_decimal_into, push_f64_prec, push_u64, write_finite};

    fn formatted(v: f64, prec: usize) -> String {
        let mut buf = Vec::new();
        push_f64_prec(&mut buf, v, prec);
        String::from_utf8(buf).expect("utf8")
    }

    #[test]
    fn matches_std_fixed_precision() {
        let vals = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            0.9045,
            6.975_299_999_999_995,
            63.546,
            1.008,
            15.3456,
            90.0,
            218.0,
            1e-6,
            -1.23456789,
            10.0,
        ];
        for prec in [0usize, 6] {
            for v in vals {
                let got = formatted(v, prec);
                let exp = format!("{v:.prec$}");
                assert_eq!(got, exp, "v={v:?} prec={prec}");
            }
        }
    }

    #[test]
    fn fixed6_matches_std_where_scaling_does_not() {
        let vals = [
            9.9999995,
            5e-7,
            999_999.999_999_5,
            1e20,
            -1e20,
            1e308,
            -1e308,
            f64::MAX,
            -f64::MAX,
            5.118_777_491_767_015e14,
        ];
        for v in vals {
            let got = formatted(v, 6);
            let exp = format!("{v:.6}");
            assert_eq!(got, exp, "v={v:?}");
        }
    }

    #[test]
    fn fixed_decimal_matches_ryu_including_edges() {
        let mut ryu_buf = ryu::Buffer::new();
        let mut values = vec![
            0.0,
            -0.0,
            1.0,
            -1.0,
            10.0,
            97.0,
            -97.0,
            63.546,
            0.5,
            0.125,
            1.5,
            -0.1,
            0.1 + 0.2,
            1.0 / 3.0,
            -9088916957.866665,
            -9345863084.186747,
            9663676416.00047,
            1e15,
            -1e15,
            1e16,
            1e20,
            -1e20,
            1e-6,
            1e-10,
            f64::MIN_POSITIVE,
            f64::MAX,
            f64::MIN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
        ];
        let mut state = 0x1234_5678_9abc_def0u64;
        for _ in 0..256 {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            values.push(f64::from_bits(state));
        }
        for value in values {
            let mut got = Vec::new();
            let mut scratch = ryu::Buffer::new();
            super::push_round_trip(&mut got, &mut scratch, None, value);
            let expect = ryu_buf.format(value);
            if value.is_nan() {
                assert_eq!(std::str::from_utf8(&got).unwrap(), expect);
                continue;
            }
            assert_eq!(std::str::from_utf8(&got).unwrap(), expect, "{value:?}");
        }
    }

    fn old_fixed(mag: f64) -> Option<(u64, u32)> {
        if mag <= 1e16 && mag.fract() == 0.0 {
            let n = mag as u64;
            if n < 10u64.pow(16) && n as f64 == mag {
                return Some((n, 0));
            }
        }
        let mut scale = 10.0f64;
        for d in 1u32..=6 {
            let scaled = mag * scale;
            if !scaled.is_finite() || scaled > 1e16 {
                break;
            }
            let nearest = scaled.round();
            let n = nearest as u64;
            if nearest == n as f64 && (n as f64) / scale == mag {
                let mut n = n;
                let mut places = d;
                while places > 0 && n.is_multiple_of(10) {
                    n /= 10;
                    places -= 1;
                }
                if places == 0 {
                    if n >= 10u64.pow(16) {
                        return None;
                    }
                    return Some((n, 0));
                }
                let digits = super::count_digits(n);
                let kk = digits as i32 - places as i32;
                if !(kk > -5 && kk <= 16) {
                    return None;
                }
                return Some((n, places));
            }
            scale *= 10.0;
        }
        None
    }

    #[test]
    fn one_scale_matches_the_six_step_search() {
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut values = vec![
            -9283744841.119225_f64,
            0.6394,
            -9088916957.866665,
            -9345863084.186747,
            9663676416.00047,
            -0.0001,
            1.25,
            97.0,
            -0.0,
            1.0e-7,
            -1.0e-7,
            1.0e20,
            -1.0e20,
            1.0e16,
            0.5,
            1.5,
            2.5,
            f64::MIN,
            f64::MAX,
        ];
        for _ in 0..50_000 {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            values.push(f64::from_bits(state));
        }
        for value in values {
            if !value.is_finite() {
                continue;
            }
            let mag = value.abs();
            let old = old_fixed(mag);
            let new = super::fixed_decimal_parts(mag);
            if new != old {
                let mut got = Vec::new();
                let mut scratch = ryu::Buffer::new();
                super::push_round_trip(&mut got, &mut scratch, None, value);
                let mut ryu_buf = ryu::Buffer::new();
                let expect = ryu_buf.format(value);
                assert_eq!(
                    std::str::from_utf8(&got).unwrap(),
                    expect,
                    "{value:?} old={old:?} new={new:?}"
                );
                continue;
            }
            if let Some((n, places)) = new {
                let mut fast = [0u8; 32];
                let mut slow = [0u8; 32];
                let nfast =
                    super::write_fixed_digits(&mut fast, value.is_sign_negative(), n, places);
                let mut i = slow.len();
                let mut x = n;
                if x == 0 {
                    i -= 1;
                    slow[i] = b'0';
                } else {
                    while x > 0 {
                        i -= 1;
                        slow[i] = b'0' + (x % 10) as u8;
                        x /= 10;
                    }
                }
                let digs = &slow[i..];
                let mut expect = Vec::new();
                if value.is_sign_negative() {
                    expect.push(b'-');
                }
                if places == 0 {
                    expect.extend_from_slice(digs);
                    expect.extend_from_slice(b".0");
                } else {
                    let kk = digs.len() as i32 - places as i32;
                    if kk > 0 {
                        let cut = kk as usize;
                        expect.extend_from_slice(&digs[..cut]);
                        expect.push(b'.');
                        expect.extend_from_slice(&digs[cut..]);
                    } else {
                        expect.extend_from_slice(b"0.");
                        expect.extend(std::iter::repeat_n(b'0', (-kk) as usize));
                        expect.extend_from_slice(digs);
                    }
                }
                assert_eq!(&fast[..nfast], expect.as_slice(), "{value:?} {n} {places}");
            }
        }
    }

    #[test]
    fn round_trip_spelling_matches_ryu_on_repeated_and_unique_rows() {
        use crate::iterators::ConFrameIterator;
        use crate::writer::ConFrameWriter;
        let mut text = String::from(
            "bench\n{\"con_spec_version\":2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n0 0\n0 0 1\n1\n6\n12.0\nCu\nCoordinates of Component 1\n",
        );
        for i in 0..6 {
            let x = (i % 2) as f64 * 1.5 + 0.25;
            let y = 3.25;
            let z = if i == 3 {
                -0.0
            } else {
                (i as f64) * 0.0010000001
            };
            text.push_str(&format!("   {x:.17}    {y:.17}    {z:.17} 0 {i}\n"));
        }
        // Repeated velocities share the column cache with the coordinates.
        text.push_str("\nCu\nVelocities of Component 1\n");
        for i in 0..6 {
            let vx = 0.125;
            let vy = if i % 2 == 0 { 0.5 } else { -0.5 };
            let vz = (i as f64) * 1.0e-4;
            text.push_str(&format!("   {vx:.17}    {vy:.17}    {vz:.17} 0 {i}\n"));
        }
        let frames: Vec<_> = ConFrameIterator::new(&text)
            .map(|frame| frame.expect("parse"))
            .collect();
        let mut values = Vec::new();
        for index in 0..frames[0].atom_data.len() {
            values.extend(frames[0].xyz_at(index));
        }
        for atom in &frames[0].atom_data {
            if let Some(v) = atom.velocity() {
                values.extend(v);
            }
        }
        let mut buf = Vec::new();
        {
            let mut writer = ConFrameWriter::new(&mut buf);
            writer.extend(frames.iter()).unwrap();
        }
        let written = String::from_utf8(buf).unwrap();
        let mut ryu = ryu::Buffer::new();
        let mut spelled = Vec::new();
        for line in written.lines() {
            let toks: Vec<_> = line.split_whitespace().collect();
            if toks.len() >= 5
                && toks[0].contains('.')
                && toks[3].bytes().all(|b| b.is_ascii_digit())
            {
                spelled.extend(toks[..3].iter().map(|tok| (*tok).to_string()));
            }
        }
        assert_eq!(spelled.len(), values.len());
        for (got, value) in spelled.iter().zip(values) {
            let expect = if value.is_finite() {
                ryu.format_finite(value).to_string()
            } else {
                ryu.format(value).to_string()
            };
            assert_eq!(got, &expect, "value {value:?}");
        }
    }

    #[test]
    fn fixed_decimal_matches_ryu_or_falls_back_to_it() {
        let mut values = vec![
            0.0,
            -0.0,
            1.0,
            -2.0,
            10.0,
            99.0,
            100.0,
            0.1,
            0.01,
            0.001,
            0.0001,
            0.0002,
            -0.0001,
            1.5,
            0.25,
            0.125,
            63.546,
            12.0,
            90.0,
            3.25,
            0.5,
            -0.5,
            1.0e-4,
            1.25,
            218.0,
            6.975_299_999_999_995,
            1.008,
            15.3456,
            -1.23456789,
            1e-6,
            1e16,
            1e20,
        ];
        for i in 0..200 {
            values.push(i as f64);
            values.push((i as f64) * 0.001);
            values.push((i as f64) * 0.0001);
            values.push(-(i as f64) * 0.001);
        }
        let mut ryu = ryu::Buffer::new();
        for value in values {
            let mut buf = Vec::new();
            write_finite(&mut buf, value);
            let expect = ryu.format_finite(value);
            assert_eq!(std::str::from_utf8(&buf).unwrap(), expect, "{value:?}");
            if encode_fixed_decimal_into(value).is_none() {
                continue;
            }
        }
    }

    #[test]
    fn u64_matches_decimal_display() {
        let mut values = vec![0, 1, 9, 10, 11, 99, 100, 101, 999, 1000, 50000, u64::MAX];
        values.extend(0..200);
        for n in values {
            let mut buf = Vec::new();
            push_u64(&mut buf, n);
            assert_eq!(std::str::from_utf8(&buf).unwrap(), n.to_string());
        }
    }
}

#[cfg(test)]
mod section_arity_tests {
    use super::require_unreserved_section_arity;
    use serde_json::json;

    /// CON-section.16. Major 3 lists a new section from minor 2. Major 4 lists one from minor 1.
    #[test]
    fn minor2_lists_a_new_section_in_section_arity() {
        let widgets = vec![json!("widgets")];
        let err =
            require_unreserved_section_arity(3, 2, &widgets, &serde_json::Map::new()).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("section_arity"), "{msg}");

        let mut listed = serde_json::Map::new();
        listed.insert("section_arity".into(), json!({"widgets": 3}));
        require_unreserved_section_arity(3, 2, &widgets, &listed).unwrap();

        let reserved = vec![json!("velocities"), json!("energies")];
        require_unreserved_section_arity(3, 2, &reserved, &serde_json::Map::new()).unwrap();
        require_unreserved_section_arity(3, 1, &widgets, &serde_json::Map::new()).unwrap();
        // Major 4 reserves the table at minor 0, so minor 1 must list the section.
        require_unreserved_section_arity(4, 1, &widgets, &serde_json::Map::new()).unwrap_err();
        require_unreserved_section_arity(4, 0, &widgets, &serde_json::Map::new()).unwrap();
    }
}

#[cfg(test)]
mod allocate_len_tests {
    use super::allocate_len;
    use std::fs::File;

    /// The scratch ends at the requested length on every host. macOS has no
    /// `posix_fallocate`, so this is the check that `F_PREALLOCATE` or
    /// `set_len` still leaves that length.
    #[test]
    fn temp_file_ends_at_the_requested_length() {
        let dir = tempfile::tempdir().unwrap();
        let file = File::create(dir.path().join("scratch")).unwrap();
        allocate_len(&file, 4096).unwrap();
        assert_eq!(file.metadata().unwrap().len(), 4096);
        allocate_len(&file, 100).unwrap();
        assert_eq!(file.metadata().unwrap().len(), 100);
    }
}

#[cfg(test)]
mod publish_on_every_host {
    use super::publish_ranked_slices;

    /// macOS renames a scratch reserved with `F_PREALLOCATE`. Windows
    /// renames a scratch extended with `set_len`. Linux may use an unnamed
    /// file. The published bytes and the absence of a scratch are the same.
    #[test]
    fn ranked_slices_replace_the_destination_and_leave_no_scratch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pieces.bin");
        std::fs::write(&path, b"previous").unwrap();
        publish_ranked_slices(&path, &[b"ab", &[], b"cde"], false, false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abcde");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".readcon-write-") || name.ends_with(".rewrite"))
            .collect();
        assert!(names.is_empty(), "scratch left behind: {names:?}");
    }
}

#[cfg(test)]
mod publish_tests {
    use super::*;
    use crate::fsclass::forced;
    #[cfg(unix)]
    use std::path::PathBuf;

    #[cfg(unix)]
    pub(super) fn scratches(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains(".readcon-write-"))
            .collect()
    }

    #[test]
    fn names_in_one_process_differ() {
        let dir = Path::new("dir");
        assert_ne!(scratch_name(dir), scratch_name(dir));
    }

    #[test]
    fn a_scratch_name_in_use_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let taken = dir.path().join("taken");
        std::fs::write(&taken, b"keep").unwrap();
        let err = create_scratch(&taken, true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        #[cfg(target_os = "linux")]
        if let Some(file) = open_unnamed(dir.path()) {
            let dest = dir.path().join("dest");
            for dest in [None, Some(dest.as_path())] {
                let err = link_unnamed(&file, &taken, dest).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
            }
            assert!(!dest.exists());
        }
        assert_eq!(std::fs::read(&taken).unwrap(), b"keep");
    }

    /// How often `body` does something in `mask` to a scratch name in `dir`.
    #[cfg(all(target_os = "linux", not(miri)))]
    fn scratch_events(dir: &Path, mask: u32, body: impl FnOnce()) -> usize {
        use std::os::fd::FromRawFd;
        let name = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(unsafe { libc::inotify_add_watch(fd, name.as_ptr(), mask) } >= 0);
        let mut events = unsafe { File::from_raw_fd(fd) };
        body();
        let mut seen = [0u8; 4096];
        let n = events.read(&mut seen).unwrap_or(0);
        let mark = b".readcon-write-";
        seen[..n].windows(mark.len()).filter(|w| w == mark).count()
    }

    /// Closing a second descriptor can take the only report of a failed
    /// writeback, so the staged one is the only one.
    #[cfg(all(target_os = "linux", not(miri)))]
    #[test]
    fn slices_are_stored_through_the_staged_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        // The close keeps two opens from being reported as one, and the only
        // one has the final name.
        let mask = libc::IN_OPEN | libc::IN_CLOSE_WRITE;
        let events = scratch_events(dir.path(), mask, || {
            let out = dir.path().join("out");
            publish_ranked_slices(&out, &[b"ab", b"c"], false, false).unwrap();
        });
        assert_eq!(events, 1);
    }

    /// The first publish links the file under its name. The second replaces it.
    #[cfg(all(target_os = "linux", not(miri)))]
    #[test]
    fn a_new_file_needs_no_scratch_name() {
        let dir = tempfile::tempdir().unwrap();
        if open_unnamed(dir.path()).is_none() {
            return;
        }
        let path = dir.path().join("out.con");
        for text in [b"new", b"old"] {
            let events = scratch_events(dir.path(), libc::IN_CREATE, || {
                publish_new(&path, |err| err, |file| file.write_all(text)).unwrap();
            });
            assert_eq!(events, usize::from(text == b"old"));
            assert_eq!(std::fs::read(&path).unwrap(), text);
        }
        assert!(scratches(dir.path()).is_empty());
    }

    #[cfg(all(target_os = "linux", not(any(miri, tsan_run))))]
    fn blocked_signals() -> [bool; 2] {
        unsafe {
            let mut set = std::mem::zeroed::<libc::sigset_t>();
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut set);
            [libc::SIGINT, libc::SIGCHLD].map(|signal| libc::sigismember(&set, signal) == 1)
        }
    }

    /// What `in_child` returns, and whether its child wrote to this memory.
    #[cfg(all(target_os = "linux", not(any(miri, tsan_run))))]
    fn run_in_child() -> (i32, bool) {
        use std::sync::atomic::{AtomicU32, Ordering};
        let parent = std::process::id();
        let shared = AtomicU32::new(parent);
        let before = blocked_signals();
        let code = in_child(|| {
            shared.store(unsafe { libc::getpid() } as u32, Ordering::Relaxed);
            if blocked_signals() == [true; 2] {
                libc::ENOSPC
            } else {
                0
            }
        });
        assert_eq!(blocked_signals(), before);
        (code.unwrap(), shared.into_inner() != parent)
    }

    #[cfg(all(target_os = "linux", not(any(miri, tsan_run))))]
    #[test]
    fn a_child_uses_the_memory_of_its_parent() {
        assert_eq!(run_in_child(), (libc::ENOSPC, child_may_share_memory()));
    }

    /// Run `body` where a `clone` that shares memory is refused, as in some
    /// sandboxes. `None` where such a filter cannot be installed.
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        not(any(miri, tsan_run))
    ))]
    fn without_clone<T: Send + 'static>(body: fn() -> T) -> Option<T> {
        let step = |code: u32, k: u32, jt, jf| libc::sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        };
        // The filter ends with the thread that installs it.
        let thread = std::thread::spawn(move || {
            let (load, ret) = (libc::BPF_LD | libc::BPF_ABS, libc::BPF_RET);
            // `seccomp_data` starts with the call and has its first argument at 16.
            let mut filter = [
                step(load, 0, 0, 0),
                step(libc::BPF_JMP | libc::BPF_JEQ, libc::SYS_clone as u32, 0, 3),
                step(load, 16, 0, 0),
                step(libc::BPF_JMP | libc::BPF_JSET, libc::CLONE_VM as u32, 0, 1),
                step(ret, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32, 0, 0),
                step(ret, libc::SECCOMP_RET_ALLOW, 0, 0),
            ];
            let program = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_mut_ptr(),
            };
            let (own, mode) = (libc::PR_SET_NO_NEW_PRIVS, libc::SECCOMP_MODE_FILTER);
            let refused = unsafe {
                libc::prctl(own, 1, 0, 0, 0) == 0
                    && libc::prctl(libc::PR_SET_SECCOMP, mode, &program) == 0
            };
            refused.then(body)
        });
        thread.join().unwrap()
    }

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        not(any(miri, tsan_run))
    ))]
    #[test]
    fn a_child_is_forked_where_clone_is_refused() {
        if let Some(ran) = without_clone(run_in_child) {
            assert_eq!(ran, (libc::ENOSPC, false));
        }
    }

    /// Another wait takes the child first, as one for any child can. The
    /// destination was already replaced then, so an error would be wrong.
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        not(any(miri, tsan_run))
    ))]
    #[test]
    fn a_child_that_another_wait_took_still_reports() {
        fn check() {
            let die = || unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
            let runs: [(&dyn Fn() -> i32, _); _] = [
                (&|| libc::ENOSPC, Some(libc::ENOSPC)),
                (&|| 0, Some(0)),
                (&die, None),
            ];
            for (run, expect) in runs {
                for taken in [false, true] {
                    let own = AtomicI32::new(Child::NOTHING);
                    let child = Child::start(&run, &own).unwrap();
                    if taken {
                        let null = std::ptr::null_mut();
                        let pid = unsafe { libc::waitpid(child.pid, null, libc::__WALL) };
                        assert_eq!(pid, child.pid);
                    }
                    assert_eq!(child.wait().ok(), expect);
                }
            }
        }
        check();
        without_clone(check);
    }

    /// The parent is killed while its child waits. The child then goes on and
    /// reads the parent's memory.
    #[cfg(all(target_os = "linux", not(any(miri, tsan_run))))]
    #[test]
    fn a_child_outlives_a_killed_parent() {
        use std::os::fd::AsRawFd;
        let (mut started, tell_started) = std::io::pipe().unwrap();
        let (wait, mut go_on) = std::io::pipe().unwrap();
        let (mut finished, tell_finished) = std::io::pipe().unwrap();
        let text = vec![b'x'; 8192];
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            let text = text.clone();
            let _ = in_child(|| unsafe {
                let mut byte = 0u8;
                libc::write(tell_started.as_raw_fd(), text.as_ptr().cast(), 1);
                libc::read(wait.as_raw_fd(), (&raw mut byte).cast(), 1);
                libc::write(tell_finished.as_raw_fd(), text.as_ptr().cast(), text.len());
                0
            });
            unsafe { libc::_exit(0) };
        }
        let mut seen = vec![0u8; text.len()];
        started.read_exact(&mut seen[..1]).unwrap();
        let mut status = 0;
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, &mut status, 0);
        }
        assert!(libc::WIFSIGNALED(status));
        go_on.write_all(b"g").unwrap();
        finished.read_exact(&mut seen).unwrap();
        assert_eq!(seen, text);
    }

    /// A wait for any child, as in the `SIGCHLD` handler of an event loop,
    /// does not collect the child, nor does the kernel where the signal is
    /// ignored. A forked child has no such protection. Each case runs in a
    /// process of its own, so the other tests keep their children.
    #[cfg(all(target_os = "linux", not(any(miri, tsan_run))))]
    #[test]
    fn a_child_is_left_for_its_own_parent_to_collect() {
        if !run_in_child().1 {
            return;
        }
        for (handler, flags) in [
            (libc::SIG_DFL, 0),
            (libc::SIG_IGN, 0),
            (libc::SIG_DFL, libc::SA_NOCLDWAIT),
        ] {
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0);
            let mut status = 0;
            unsafe {
                if pid == 0 {
                    let mut action = std::mem::zeroed::<libc::sigaction>();
                    action.sa_sigaction = handler;
                    action.sa_flags = flags;
                    let set = libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut());
                    let mut info = std::mem::zeroed();
                    let own = AtomicI32::new(Child::NOTHING);
                    let taken = Child::start(&|| 0, &own).is_err()
                        || libc::waitid(libc::P_ALL, 0, &mut info, libc::WEXITED) == 0;
                    let code = in_child(|| libc::ENOSPC).ok();
                    let failed = set != 0 || taken || code != Some(libc::ENOSPC);
                    libc::_exit(i32::from(failed));
                }
                assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
            }
            assert!(libc::WIFEXITED(status));
            assert_eq!(libc::WEXITSTATUS(status), 0, "{handler} {flags}");
        }
    }

    /// `write` stores one byte, then is interrupted, then stores the rest.
    #[test]
    fn a_short_or_interrupted_write_goes_on() {
        let stored = std::cell::RefCell::new(Vec::new());
        let calls = std::cell::Cell::new(0);
        write_all_with(b"abcde", 7, |rest, at| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = if calls.get() == 1 { 1 } else { rest.len() };
            stored.borrow_mut().push((at, rest[..n].to_vec()));
            Ok(n)
        })
        .unwrap();
        assert_eq!(
            *stored.borrow(),
            [(7, b"a".to_vec()), (8, b"bcde".to_vec())]
        );
        let full = write_all_with(b"a", 0, |_, _| Ok(0)).unwrap_err();
        assert_eq!(full.kind(), io::ErrorKind::WriteZero);
    }

    fn store(dest: &Path) -> io::Result<()> {
        publish_or_truncate(dest, |err| err, |file| file.write_all(b"new"))
    }

    #[cfg(unix)]
    #[test]
    fn a_file_with_one_name_is_replaced() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        store(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::write(&path, b"previous").unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o640)).unwrap();
        let mut reader = File::open(&path).unwrap();
        store(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
        let mut seen = Vec::new();
        reader.read_to_end(&mut seen).unwrap();
        assert_eq!(seen, b"previous");
        assert_eq!(scratches(dir.path()), Vec::<PathBuf>::new());
    }

    #[cfg(all(target_os = "linux", not(miri)))]
    #[test]
    fn a_file_that_a_rename_would_change_is_written_in_place() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let old = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"previous").unwrap();
            path
        };
        let number = |path: &Path| std::fs::metadata(path).unwrap().ino();

        let (target, missing) = (old("target"), dir.path().join("missing"));
        let link = dir.path().join("link");
        for target in [&target, &missing] {
            symlink(target, &link).unwrap();
            store(&link).unwrap();
            assert!(link.is_symlink());
            assert_eq!(std::fs::read(target).unwrap(), b"new");
            std::fs::remove_file(&link).unwrap();
        }

        let (path, other) = (old("name"), dir.path().join("other"));
        std::fs::hard_link(&path, &other).unwrap();
        store(&path).unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"new");
        assert_eq!(number(&path), number(&other));

        let full = store(Path::new("/dev/full")).unwrap_err();
        assert_eq!(full.raw_os_error(), Some(libc::ENOSPC));

        let pipe = dir.path().join("pipe");
        let name = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let reader = std::thread::spawn({
            let pipe = pipe.clone();
            move || std::fs::read(pipe).unwrap()
        });
        store(&pipe).unwrap();
        assert_eq!(reader.join().unwrap(), b"new");

        // Permissions do not stop root.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let mode = |path: &Path, mode| {
            std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
        };
        let shut = dir.path().join("shut");
        std::fs::create_dir(&shut).unwrap();
        let (path, fixed) = (old("shut/out"), old("fixed"));
        let before = number(&path);
        mode(&shut, 0o500);
        mode(&fixed, 0o400);
        let (written, refused) = (store(&path), store(&fixed));
        mode(&shut, 0o700);
        written.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(number(&path), before);
        assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&fixed).unwrap(), b"previous");
        assert_eq!(scratches(dir.path()), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_rename_that_is_refused_for_a_moment_is_tried_again() {
        use io::ErrorKind::{ExecutableFileBusy, NotFound, PermissionDenied};
        let run = |refusals: usize, kind: io::ErrorKind| {
            let (mut calls, mut waits) = (0, 0);
            let rename = || {
                calls += 1;
                if calls <= refusals {
                    Err(kind.into())
                } else {
                    Ok(())
                }
            };
            let done = retry_busy(rename, |_| waits += 1);
            (done.is_ok(), calls, waits)
        };
        assert_eq!(run(0, PermissionDenied), (true, 1, 0));
        assert_eq!(run(3, PermissionDenied), (true, 4, 3));
        assert_eq!(run(3, ExecutableFileBusy), (true, 4, 3));
        assert_eq!(run(9, PermissionDenied), (false, 4, 3));
        assert_eq!(run(1, NotFound), (false, 1, 0));
    }

    #[test]
    fn a_remote_file_has_a_name_before_it_is_published() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.con");
        let named = |class| {
            forced(class, None, || Unpublished::create(&path))
                .unwrap()
                .scratch
                .is_some()
        };
        assert!(named(FsClass::Network));
        assert_eq!(
            [FsClass::Local, FsClass::Parallel].map(named),
            [open_unnamed(dir.path()).is_none(); 2]
        );
    }

    /// A client reads a page that a write covers in part only for a file
    /// that is open for reading too.
    #[test]
    fn a_remote_store_is_open_for_writing_only() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.con");
        let reads = |class| {
            let staged = forced(class, None, || Unpublished::create(&path)).unwrap();
            (&staged.file).read(&mut [0]).is_ok()
        };
        assert!(!reads(FsClass::Network));
        assert!(reads(FsClass::Local));
        // Nothing is known of the filesystem of the first file.
        let first = forced(FsClass::Network, None, || Unpublished::named(&path, true));
        assert!((&first.unwrap().file).read(&mut [0]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_publish_returns_its_errno() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.con");
        std::fs::create_dir(&path).unwrap();
        let err = publish_new(&path, |err| err, |file| file.write_all(b"new")).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EISDIR), "{err}");
        assert_eq!(scratches(dir.path()), Vec::<PathBuf>::new());
    }

    /// An unnamed and a named scratch both take the umask.
    #[cfg(unix)]
    #[test]
    fn a_published_file_has_the_mode_of_a_created_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |name: &str| {
            let meta = std::fs::metadata(dir.path().join(name)).unwrap();
            meta.permissions().mode() & 0o777
        };
        File::create(dir.path().join("created")).unwrap();
        publish_new(&dir.path().join("unnamed"), |err| err, |_| Ok(())).unwrap();
        publish_bytes(&dir.path().join("named"), b"").unwrap();
        assert_eq!(mode("unnamed"), mode("created"));
        assert_eq!(mode("named"), mode("created"));
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_mode() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private.con");
        let link = dir.path().join("link.con");
        let create = |mode| {
            let _ = std::fs::remove_file(&path);
            File::create(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let slices = |rewrite| publish_ranked_slices(&path, &[b"new"], rewrite, true);
        let writes: [(&str, &dyn Fn() -> io::Result<()>); _] = [
            ("unnamed", &|| publish_new(&path, |err| err, |_| Ok(()))),
            ("named", &|| publish_bytes(&path, b"new")),
            ("ranked", &|| slices(false)),
            ("new spare", &|| slices(true)),
            ("parked spare", &|| slices(true)),
        ];
        for (label, write) in writes {
            for kept in [0o640, 0o600] {
                create(kept);
                write().unwrap();
                assert_eq!(mode(&path), kept, "{label}");
            }
        }
        create(0o400);
        publish_bytes(&path, b"new").unwrap();
        assert_eq!(mode(&path), 0o600);
        symlink(&path, &link).unwrap();
        publish_bytes(&link, b"new").unwrap();
        assert_eq!(mode(&link), 0o600);
    }

    /// The group of a project directory is often not the first one of its user.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_replaced_file_keeps_its_group() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project.con");
        File::create(&path).unwrap();
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let groups = status.lines().find_map(|line| line.strip_prefix("Groups:"));
        let own = std::fs::metadata(&path).unwrap().gid();
        let other = groups
            .unwrap()
            .split_whitespace()
            .map(|gid| gid.parse().unwrap())
            .find(|&gid: &u32| gid != own && chown(&path, None, Some(gid)).is_ok());
        // A user with one group cannot make such a file.
        let Some(other) = other else { return };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        publish_bytes(&path, b"new").unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!((meta.gid(), meta.mode() & 0o777), (other, 0o640));
    }

    /// The formatters are still blocked in `send` when the first write fails.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_ends_a_threaded_write() {
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let text = include_str!("../resources/test/tiny_cuh2.con");
            let frame = crate::iterators::ConFrameIterator::new(text)
                .next()
                .unwrap()
                .unwrap();
            let frames = vec![&frame; 200];
            let full = File::options().write(true).open("/dev/full").unwrap();
            done.send(pipe_groups(&full, &frames, 8, None, false, false))
        });
        let limit = std::time::Duration::from_secs(60);
        match wait.recv_timeout(limit).expect("the write returns") {
            Err(WriteError::Io(err)) => assert_eq!(err.raw_os_error(), Some(libc::ENOSPC)),
            other => panic!("{other:?}"),
        }
    }

    /// The hold name has the old spare after a crash between two renames.
    #[test]
    fn a_rewrite_uses_a_spare_and_then_a_held_one() {
        for (spare, hold, text) in [
            (None, None, ""),
            (Some("spare"), None, "spare"),
            (None, Some("hold"), "hold"),
            (Some("spare"), Some("hold"), "spare"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("out");
            let (spare_name, hold_name) = rewrite_names(&path).unwrap();
            for (name, old) in [(&spare_name, spare), (&hold_name, hold)] {
                if let Some(old) = old {
                    std::fs::write(name, old).unwrap();
                }
            }
            let (opened, _file) = open_rewrite_spare(&path).unwrap();
            assert_eq!(std::fs::read_to_string(opened).unwrap(), text);
            assert!(!hold_name.exists());
        }
    }
}

/// Every write path with a filesystem that must not be mapped, or a map
/// that the system refuses.
#[cfg(test)]
mod network_files {
    #[cfg(unix)]
    use super::publish_tests::scratches;
    use super::*;
    use crate::fsclass::forced;

    fn frame(n: usize) -> ConFrame {
        let mut builder = ConFrameBuilder::new([10.0; 3], [90.0; 3]);
        for i in 0..n {
            let x = i as f64 / 97.0;
            builder.add_atom("Cu", x, x + 0.1, -x, [false; 3], i as u64, 63.546);
        }
        builder.build().unwrap()
    }

    /// `pwrite` works on a handle without read access and a shared map
    /// fails with `EACCES`.
    fn write_only(path: &Path) -> File {
        File::create(path).unwrap()
    }

    #[test]
    fn packed_frames_are_written_without_a_map() {
        let dir = tempfile::tempdir().unwrap();
        // The first three frames share one buffer. The last is longer than
        // that buffer.
        let frames = [150, 1, 7, 600].map(frame);
        let refs: Vec<&ConFrame> = frames.iter().collect();
        let texts: Vec<Vec<u8>> = refs
            .iter()
            .map(|frame| format_group_bytes(&[frame], 1, None, false, false).unwrap())
            .collect();
        let lengths: Vec<usize> = texts.iter().map(Vec::len).collect();
        assert!(lengths[..3].iter().sum::<usize>() < PWRITE_PACKED_BYTES);
        assert!(lengths[3] > PWRITE_PACKED_BYTES);
        for (class, workers) in [
            (FsClass::Network, 1),
            (FsClass::Network, 3),
            (FsClass::Local, 3),
        ] {
            let path = dir.path().join("packed.con");
            let file = write_only(&path);
            forced(class, None, || {
                place_packed(&file, &refs, &lengths, workers, None, false, false).unwrap();
            });
            assert!(std::fs::read(&path).unwrap() == texts.concat(), "{workers}");
        }
        // A stale price is still reported as drift.
        let mut stale = lengths.clone();
        stale[1] += 1;
        let file = write_only(&dir.path().join("stale.con"));
        let err = forced(FsClass::Network, None, || {
            place_packed(&file, &refs, &stale, 1, None, false, false).unwrap_err()
        });
        assert!(is_packed_drift(&err), "{err}");
    }

    /// One atom leaves one worker, and the pipeline needs a thread to
    /// format beside the one that writes.
    #[cfg(feature = "parallel")]
    #[test]
    fn coordinate_rows_are_written_without_a_map() {
        let dir = tempfile::tempdir().unwrap();
        for n in [1, 2, 3, 4097] {
            let frame = frame(n);
            let serial = write_frames_to_vec(std::slice::from_ref(&frame)).unwrap();
            for (class, workers) in [
                (FsClass::Network, 1),
                (FsClass::Network, 2),
                (FsClass::Network, 8),
                (FsClass::Local, 2),
                (FsClass::Local, 8),
            ] {
                let path = dir.path().join("rows.con");
                let mut writer = ConFrameWriter::new(Vec::<u8>::new())
                    .parallel_atoms(workers)
                    .map_rows(true)
                    .mapped_file(write_only(&path));
                forced(class, None, || {
                    writer.write_frame(&frame).unwrap();
                });
                drop(writer);
                let got = std::fs::read(&path).unwrap();
                assert!(got == serial, "n={n} workers={workers}");
            }
        }
    }

    #[test]
    fn parts_are_stored_without_a_map() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("parts");
        let file = write_only(&path);
        let parts = [b"ab".to_vec(), Vec::new(), b"cde".to_vec()];
        forced(FsClass::Tmpfs, None, || store_disjoint_parts(&file, &parts)).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abcde");
    }

    /// The OrangeFS client drops a range when the next write is before it.
    #[cfg(unix)]
    #[test]
    fn an_ordered_file_is_written_from_front_to_back() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        let frames: Vec<ConFrame> = (0..8).map(|_| frame(200)).collect();
        let refs: Vec<&ConFrame> = frames.iter().collect();
        let lengths = packed_frame_lengths(&refs, 4, None, false, false).unwrap();
        let text = format_group_bytes(&refs, 1, None, false, false).unwrap();
        let check = |label: &str, want: &[u8], write: &dyn Fn(&File) -> io::Result<()>| {
            let threads = |class| {
                let _ = std::fs::remove_file(&path);
                let file = write_only(&path);
                let meta = file.metadata().unwrap();
                let id = (meta.dev(), meta.ino());
                let take = || -> Vec<_> {
                    let mut noted = PWRITES.lock().unwrap();
                    noted.extract_if(.., |note| note.0 == id).collect()
                };
                // A removed file of another test may have had this inode.
                take();
                forced(class, None, || write(&file)).unwrap();
                assert!(std::fs::read(&path).unwrap() == want, "{label}");
                let mine = take();
                let sorted = mine.is_sorted_by_key(|note| note.1);
                let threads: std::collections::HashSet<_> =
                    mine.iter().map(|note| note.2).collect();
                (sorted, threads.len())
            };
            assert!(threads(FsClass::Parallel).1 > 1, "{label}");
            let (sorted, threads) = threads(FsClass::Ordered);
            assert!(sorted && threads <= 1, "{label}");
        };
        check("groups", &text, &|file| {
            place_packed(file, &refs, &lengths, 4, None, false, false).map_err(io::Error::other)
        });
        let parts: Vec<Vec<u8>> = text.chunks(5000).map(<[u8]>::to_vec).collect();
        check("parts", &text, &|file| store_disjoint_parts(file, &parts));
        let slices: Vec<&[u8]> = text.chunks(5000).collect();
        check("slices", &text, &|file| pwrite_borrowed(file, &slices));
        // A CON-bin writer splits frames that start with one title.
        let one = String::from_utf8(text[..lengths[0]].to_vec()).unwrap();
        let titled = format!("title{one}").repeat(8);
        let columns = |file: &File, threads| {
            let mut file = file.try_clone()?;
            crate::conbin::write_conbin_body(&mut file, &titled, false, 4096, threads)
                .map(drop)
                .map_err(io::Error::other)
        };
        columns(&write_only(&path), 1).unwrap();
        let conbin = std::fs::read(&path).unwrap();
        check("columns", &conbin, &|file| columns(file, 4));
    }

    /// A quota error that arrives when the data is stored keeps the
    /// previous file.
    #[cfg(unix)]
    #[test]
    fn a_late_write_error_is_returned_before_the_rename() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.con");
        std::fs::write(&path, b"keep").unwrap();
        let frame = frame(3);
        let check = |label: &str, write: &dyn Fn() -> io::Result<()>| {
            let err = forced(FsClass::Network, Some(libc::EDQUOT), write).unwrap_err();
            assert_eq!(err.raw_os_error(), Some(libc::EDQUOT), "{label}");
            assert_eq!(std::fs::read(&path).unwrap(), b"keep", "{label}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "{label}");
        };
        let io_error = |err: WriteError| match err {
            WriteError::Io(err) => err,
            other => panic!("{other}"),
        };
        check("bytes", &|| publish_bytes(&path, b"new"));
        check("frames", &|| {
            write_frame_refs_to_path(&path, &[&frame], 1, None, false, false).map_err(io_error)
        });
        check("shared store", &|| {
            publish_ranked_slices(&path, &[b"new"], false, false)
        });
        check("slices into the spare", &|| {
            publish_ranked_slices(&path, &[b"new"], true, false)
        });
        check("frames into the spare", &|| {
            rewrite_frame_refs_to_path(&path, &[&frame], 1, None, false, false, false)
                .map_err(io_error)
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_late_error_of_a_direct_writer_is_returned() {
        use crate::extxyz_scan::{extxyz_path_with_threads, tables_from_extxyz_bytes};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        let source = dir.path().join("in.con");
        std::fs::write(&source, write_frames_to_vec(&[frame(2)]).unwrap()).unwrap();
        let frames = |count: usize, atoms: usize| {
            let frame = format!(
                "{atoms}\nLattice=\"9 0 0 0 9 0 0 0 9\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\n{}",
                "Cu 0.5 1.5 2.5\n".repeat(atoms)
            );
            tables_from_extxyz_bytes(frame.repeat(count).as_bytes()).unwrap()
        };
        let extxyz = |count, atoms, workers| {
            let tables = frames(count, atoms);
            let pos = tables.columns.iter().find(|c| c.name == "pos").unwrap();
            let mut pos = pos.clone();
            pos.real.clone_from(&tables.positions);
            extxyz_path_with_threads(&path, count, atoms, &tables.cell, &[&pos], workers).is_ok()
        };
        let writers: [(&str, &dyn Fn() -> bool); _] = [
            ("gzip", &|| {
                crate::compression::write_gzip_members_n(&path, b"text", 1).is_ok()
            }),
            #[cfg(feature = "zstd")]
            ("zstd", &|| {
                crate::compression::write_zstd_members_n(&path, b"text", 1).is_ok()
            }),
            ("conversion", &|| {
                crate::convert::convert_path_to_con(&source, &path).is_ok()
            }),
            ("extxyz tables", &|| {
                crate::extxyz_scan::write_extxyz_path(&path, &frames(1, 2)).is_ok()
            }),
            ("extxyz serial", &|| extxyz(1, 2, 1)),
            ("extxyz frames", &|| extxyz(4, 2, 2)),
            ("extxyz atoms", &|| extxyz(1, 4096, 2)),
        ];
        for (label, write) in writers {
            assert!(forced(FsClass::Network, None, write), "{label}");
            let old = std::fs::read(&path).unwrap();
            assert!(!old.is_empty(), "{label}");
            std::fs::write(&path, b"old").unwrap();
            assert!(!forced(FsClass::Network, Some(libc::EIO), write), "{label}");
            assert_eq!(std::fs::read(&path).unwrap(), b"old", "{label}");
            assert_eq!(scratches(dir.path()), Vec::<std::path::PathBuf>::new());
            assert!(forced(FsClass::Network, None, write), "{label}");
            assert!(std::fs::read(&path).unwrap() == old, "{label}");
        }
        // These rows go to a file that the caller has opened.
        let rows = || {
            ConFrameWriter::new(Vec::<u8>::new())
                .mapped_file(File::create(&path).unwrap())
                .write_frame(&frame(2))
                .is_ok()
        };
        assert!(forced(FsClass::Network, None, rows));
        assert!(!forced(FsClass::Network, Some(libc::EIO), rows));
    }
}

#[cfg(test)]
mod weight_partition {
    use super::pack_frames_by_weight;
    use proptest::prelude::*;

    /// Groups are a half-open partition of `0..n` in file order.
    /// An empty range drops a frame; a step backwards repeats one.
    fn is_ordered_partition(n: usize, workers: usize, ranges: &[(usize, usize)]) -> bool {
        if n == 0 {
            return ranges.is_empty();
        }
        let workers = workers.max(1).min(n);
        if ranges.len() != workers {
            return false;
        }
        let mut cursor = 0usize;
        for &(start, end) in ranges {
            if start != cursor || end <= start || end > n {
                return false;
            }
            cursor = end;
        }
        cursor == n
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 64,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]
        #[test]
        fn byte_weights_do_not_drop_or_reorder_frames(
            weights in prop::collection::vec(0usize..50_000, 0..48),
            workers in 1usize..17,
        ) {
            let ranges = pack_frames_by_weight(&weights, workers);
            prop_assert!(
                is_ordered_partition(weights.len(), workers, &ranges),
                "weights={weights:?} workers={workers} ranges={ranges:?}"
            );
        }
    }
}

#[cfg(all(test, feature = "parallel"))]
mod parallel_write_tests {
    use super::{
        direct_slice_write, frame_byte_weight, pack_frames_by_weight, pipeline_format_threads,
    };

    /// Two workers used to format on one thread. The caller only writes
    /// a group it has already received, so both workers have to format.
    #[test]
    fn two_workers_both_format_frame_groups() {
        assert_eq!(pipeline_format_threads(1), 1);
        assert_eq!(pipeline_format_threads(2), 2);
        assert_eq!(pipeline_format_threads(8), 8);
    }

    /// One writer never prices the file. Two and four keep the overlapped
    /// copy. Only eight workers on a long trajectory format into the file.
    #[test]
    fn serial_and_narrow_writes_skip_the_direct_slice() {
        let long = 3_000_000;
        assert!(!direct_slice_write(1, long));
        assert!(!direct_slice_write(2, long));
        assert!(!direct_slice_write(4, long));
        assert!(direct_slice_write(8, long));
        assert!(!direct_slice_write(8, long - 1));
    }

    /// Equal frame counts would split `[1, 1, 1, 100]` into two and two,
    /// gluing the heavy frame to a light one.
    #[test]
    fn a_heavy_frame_is_not_glued_to_a_light_one() {
        assert_eq!(
            pack_frames_by_weight(&[1, 1, 1, 100], 2),
            vec![(0, 3), (3, 4)]
        );
        assert_eq!(
            pack_frames_by_weight(&[100, 1, 1, 1], 2),
            vec![(0, 1), (1, 4)]
        );
        assert_eq!(
            pack_frames_by_weight(&[4, 4, 4, 4, 4, 4, 4, 4], 4),
            vec![(0, 2), (2, 4), (4, 6), (6, 8)]
        );
    }

    #[test]
    fn velocity_lines_weigh_more_than_the_same_coordinates() {
        let con = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/tiny_cuh2.con"
        ))
        .unwrap();
        let vel = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/tiny_cuh2.convel"
        ))
        .unwrap();
        let plain = crate::iterators::frames_from_text(&con, Some(1)).unwrap();
        let moving = crate::iterators::frames_from_text(&vel, Some(1)).unwrap();
        assert!(frame_byte_weight(&moving[0]) > frame_byte_weight(&plain[0]));
        assert_eq!(
            frame_byte_weight(&moving[0]),
            plain[0].atom_data.len().max(1) * 2
        );
    }

    /// Three frames, the last with velocities. Two workers must not
    /// scramble the file when the heavy frame sits in its own group.
    #[test]
    fn packed_groups_match_the_serial_bytes() {
        let _scratch = tempfile::tempdir().unwrap();
        let con = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/tiny_cuh2.con"
        ))
        .unwrap();
        let vel = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/tiny_cuh2.convel"
        ))
        .unwrap();
        let text = format!("{con}{con}{vel}");
        let frames = crate::iterators::frames_from_text(&text, Some(1)).unwrap();
        assert!(frames.len() > 2);
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let mut serial = Vec::new();
        {
            let mut writer = super::ConFrameWriter::new(&mut serial);
            for frame in &frames {
                writer.write_frame_bound(frame).unwrap();
            }
            writer.flush().unwrap();
        }
        let path = _scratch
            .path()
            .join(format!("rc-pack-{}.con", std::process::id()));
        super::write_frame_refs_to_path(&path, &refs, 2, None, false, true).unwrap();
        let got = std::fs::read(&path).unwrap();
        assert_eq!(got, serial);
        let _ = std::fs::remove_file(&path);
    }

    /// Light frames then velocity frames. Equal frame counts put the
    /// heavy half in its own groups, more than 10% above the mean.
    /// Byte weights keep the heaviest group within 10% of that mean,
    /// and the file is still the serial byte stream.
    #[test]
    fn mixed_con_and_convel_groups_stay_within_ten_percent() {
        let _scratch = tempfile::tempdir().unwrap();
        let con = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/tiny_cuh2.con"
        ))
        .unwrap();
        let vel = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/tiny_cuh2.convel"
        ))
        .unwrap();
        let text = format!("{}{}", con.repeat(24), vel.repeat(24));
        let frames = crate::iterators::frames_from_text(&text, Some(1)).unwrap();
        assert_eq!(frames.len(), 48);
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let weights: Vec<usize> = refs.iter().map(|frame| frame_byte_weight(frame)).collect();
        let groups = 4usize;
        let ranges = super::group_frame_ranges(&refs, groups);
        let group_weight = |ranges: &[(usize, usize)]| -> Vec<u64> {
            ranges
                .iter()
                .map(|&(start, end)| weights[start..end].iter().map(|w| *w as u64).sum())
                .collect()
        };
        let weighted = group_weight(&ranges);
        let total: u64 = weighted.iter().sum();
        let mean = total as f64 / weighted.len() as f64;
        let max = *weighted.iter().max().unwrap() as f64;
        assert!(
            max <= mean * 1.10,
            "heaviest group {max} mean {mean} weights {weighted:?}"
        );
        let equal = group_weight(&super::equal_frame_ranges(frames.len(), groups));
        let equal_max = *equal.iter().max().unwrap() as f64;
        let equal_mean = total as f64 / equal.len() as f64;
        assert!(
            equal_max > equal_mean * 1.10,
            "equal frame counts should miss the 10% band: {equal:?}"
        );

        let mut serial = Vec::new();
        {
            let mut writer = super::ConFrameWriter::new(&mut serial);
            for frame in &frames {
                writer.write_frame_bound(frame).unwrap();
            }
            writer.flush().unwrap();
        }
        let path = _scratch
            .path()
            .join(format!("rc-mix-{}.con", std::process::id()));
        super::write_frame_refs_to_path(&path, &refs, 4, None, false, true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), serial);
        let _ = std::fs::remove_file(&path);
    }

    /// Unequal slices land at their prefix-sum offsets. A serial
    /// `write_all` in the wrong order, or a store that ignores an
    /// empty slice's offset, would not rebuild the concatenation.
    #[test]
    fn disjoint_parts_rebuild_the_concatenation() {
        let _scratch = tempfile::tempdir().unwrap();
        let path = _scratch
            .path()
            .join(format!("rc-parts-{}.con", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let parts = vec![
            b"aa".to_vec(),
            b"bbb".to_vec(),
            Vec::new(),
            b"cdef".to_vec(),
        ];
        super::store_disjoint_parts(&file, &parts).unwrap();
        drop(file);
        assert_eq!(std::fs::read(&path).unwrap(), b"aabbbcdef");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn round_trip_width_matches_the_spelling() {
        let mut samples = vec![
            0.0,
            -0.0,
            1.0,
            -2.0,
            20.0,
            90.0,
            63.546,
            0.001,
            0.000001,
            1e-7,
            1e-20,
            1e22,
            -1.25,
            9.983,
            f64::MIN_POSITIVE,
            f64::MAX,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        for i in 0..2000 {
            samples.push((i as f64) * 0.001);
            samples.push(-((i as f64) + 0.5) * 0.017);
        }
        let mut buf = Vec::new();
        let mut ryu = ryu::Buffer::new();
        for value in samples {
            buf.clear();
            super::push_round_trip(&mut buf, &mut ryu, None, value);
            assert_eq!(
                super::round_trip_width(value),
                buf.len(),
                "spelling {buf:?} of {value}"
            );
        }
    }

    /// Float-width lengths match a real format, and the group is written
    /// into that exact slice. A short guess would reallocate the slice.
    #[test]
    fn packed_lengths_match_formatted_frames() {
        let _scratch = tempfile::tempdir().unwrap();
        use crate::types::ConFrameBuilder;
        let frame = |shift: f64, weird: f64| {
            let mut builder = ConFrameBuilder::new([20.0, 20.0, 20.0], [90.0, 90.0, 90.0]);
            builder
                .set_units(serde_json::json!({
                    "length": "angstrom",
                    "energy": "eV",
                    "mass": "amu",
                    "time": crate::units::NATURAL_TIME_UNIT,
                }))
                .unwrap();
            builder
                .add_atom("Cu", shift, shift + 0.001, weird, [false; 3], 0, 63.546)
                .with_velocity([shift * 0.1, -0.25, 0.0]);
            builder
                .add_atom("Cu", 1.5, -2.0, 0.0, [false; 3], 1, 63.546)
                .with_velocity([0.0, 1e-20, -0.0]);
            builder.build().unwrap()
        };
        let frames: Vec<_> = (0..6)
            .map(|i| {
                frame(
                    i as f64 * 0.017,
                    if i == 3 { 1.0e22 } else { 0.125 + i as f64 },
                )
            })
            .collect();
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let lengths = super::packed_frame_lengths(&refs, 4, None, false, true)
            .expect("uniform frames have exact lengths");
        for (frame, len) in refs.iter().zip(&lengths) {
            let formatted =
                super::format_group_bytes(std::slice::from_ref(frame), 1, None, false, true)
                    .unwrap();
            assert_eq!(formatted.len(), *len);
        }
        let mut dest = vec![0u8; lengths.iter().sum()];
        let ptr = dest.as_mut_ptr();
        super::format_group_into(&refs, &mut dest, None, false, true).unwrap();
        assert_eq!(dest.as_ptr(), ptr);
        let mut serial = Vec::new();
        {
            let mut writer = super::ConFrameWriter::new(&mut serial);
            for frame in &frames {
                writer.write_frame_bound(frame).unwrap();
            }
            writer.flush().unwrap();
        }
        assert_eq!(dest, serial);
        let path = _scratch
            .path()
            .join(format!("rc-packed-{}.con", std::process::id()));
        super::write_frame_refs_to_path(&path, &refs, 4, None, false, true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), serial);
        let _ = std::fs::remove_file(&path);

        let mut other = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
        other
            .set_units(serde_json::json!({
                "length": "angstrom",
                "energy": "eV",
                "mass": "amu",
                "time": crate::units::NATURAL_TIME_UNIT,
            }))
            .unwrap();
        other
            .add_atom("H", 0.0, 0.0, 0.0, [false; 3], 0, 1.0)
            .with_velocity([0.0, 0.0, 0.0]);
        let odd = other.build().unwrap();
        let mixed = [refs[0], &odd];
        assert!(super::packed_frame_lengths(&mixed, 2, None, false, true).is_none());
        super::write_frame_refs_to_path(&path, &mixed, 2, None, false, true).unwrap();
        let mut serial = Vec::new();
        {
            let mut writer = super::ConFrameWriter::new(&mut serial);
            writer.write_frame_bound(mixed[0]).unwrap();
            writer.write_frame_bound(mixed[1]).unwrap();
            writer.flush().unwrap();
        }
        assert_eq!(std::fs::read(&path).unwrap(), serial);
        let _ = std::fs::remove_file(&path);
    }

    /// Pricing is cached for a repeat write. Editing a coordinate, or
    /// dropping the frames, must not reuse that price.
    #[test]
    fn a_coordinate_edit_reprices_the_packed_lengths() {
        use crate::types::ConFrameBuilder;
        let mut frames = Vec::new();
        for i in 0..4 {
            let mut builder = ConFrameBuilder::new([20.0, 20.0, 20.0], [90.0, 90.0, 90.0]);
            builder
                .set_units(serde_json::json!({
                    "length": "angstrom",
                    "energy": "eV",
                    "mass": "amu",
                    "time": crate::units::NATURAL_TIME_UNIT,
                }))
                .unwrap();
            builder
                .add_atom("Cu", i as f64, 0.25, 0.5, [false; 3], 0, 63.546)
                .with_velocity([0.1, 0.0, 0.0]);
            builder
                .add_atom("Cu", 1.5, -2.0, 0.0, [false; 3], 1, 63.546)
                .with_velocity([0.0, 0.2, 0.0]);
            frames.push(builder.build().unwrap());
        }
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let before = super::cached_packed_lengths(&refs, 2, None, false, true).unwrap();
        let old = before[2];
        frames[2].set_x_at(0, 1.0e22);
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let after = super::cached_packed_lengths(&refs, 2, None, false, true).unwrap();
        let formatted =
            super::format_group_bytes(std::slice::from_ref(&refs[2]), 1, None, false, true)
                .unwrap();
        assert_ne!(old, formatted.len());
        assert_eq!(after[2], formatted.len());
    }

    #[test]
    fn replacing_an_interior_frame_reprices_the_cache() {
        use crate::types::ConFrameBuilder;
        let mut frames = Vec::new();
        for i in 0..4 {
            let mut builder = ConFrameBuilder::new([20.0, 20.0, 20.0], [90.0, 90.0, 90.0]);
            builder
                .set_units(serde_json::json!({
                    "length": "angstrom",
                    "energy": "eV",
                    "mass": "amu",
                    "time": crate::units::NATURAL_TIME_UNIT,
                }))
                .unwrap();
            builder
                .add_atom("Cu", i as f64, 0.25, 0.5, [false; 3], 0, 63.546)
                .with_velocity([0.1, 0.0, 0.0]);
            builder
                .add_atom("Cu", 1.5, -2.0, 0.0, [false; 3], 1, 63.546)
                .with_velocity([0.0, 0.2, 0.0]);
            frames.push(builder.build().unwrap());
        }
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let before = super::cached_packed_lengths(&refs, 2, None, false, true).unwrap();
        let old = before[1];
        let mut replacement = ConFrameBuilder::new([20.0, 20.0, 20.0], [90.0, 90.0, 90.0]);
        replacement
            .set_units(serde_json::json!({
                "length": "angstrom",
                "energy": "eV",
                "mass": "amu",
                "time": crate::units::NATURAL_TIME_UNIT,
            }))
            .unwrap();
        replacement
            .add_atom("Cu", 1.0e22, 0.25, 0.5, [false; 3], 0, 63.546)
            .with_velocity([0.0, 0.0, 0.0]);
        replacement
            .add_atom("Cu", -1.0e-20, -2.0, 0.0, [false; 3], 1, 63.546)
            .with_velocity([0.0, 0.0, 0.0]);
        frames[1] = replacement.build().unwrap();
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let after = super::cached_packed_lengths(&refs, 2, None, false, true).unwrap();
        let formatted =
            super::format_group_bytes(std::slice::from_ref(&refs[1]), 1, None, false, true)
                .unwrap();
        assert_ne!(old, formatted.len());
        assert_eq!(after[1], formatted.len());
    }

    #[test]
    fn invalidation_clears_the_cached_lengths_slot() {
        use crate::types::ConFrameBuilder;
        let packed = super::PackedLengthsCache::new();
        let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
        builder.add_atom("Cu", 0.0, 0.0, 0.0, [false; 3], 0, 63.546);
        let frame = builder.build().unwrap();
        let refs = vec![&frame, &frame];
        let _ = super::cached_packed_lengths_in(&packed, &refs, 1, None, false, true);
        assert!(
            packed
                .entry
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .is_some()
        );
        packed.invalidate();
        assert!(
            packed
                .entry
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .is_none()
        );
    }

    #[test]
    fn format_group_into_detects_overrun_and_underrun_without_writing_past_slice() {
        use crate::types::ConFrameBuilder;
        let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
        builder.add_atom("Cu", 1.0, 2.0, 3.0, [false; 3], 0, 63.546);
        let frame = builder.build().unwrap();
        let refs = [&frame];
        let exact = super::format_group_bytes(&refs, 1, None, false, true).unwrap();

        let mut larger = vec![0xAAu8; exact.len() + 8];
        let err = super::format_group_into(&refs, &mut larger, None, false, true).unwrap_err();
        assert!(super::is_packed_drift(&err));

        let mut smaller = vec![0xAAu8; exact.len() + 4];
        let split = exact.len() - 3;
        let (dest, guard) = smaller.split_at_mut(split);
        let err = super::format_group_into(&refs, dest, None, false, true).unwrap_err();
        assert!(super::is_packed_drift(&err));
        assert!(guard.iter().all(|&b| b == 0xAA));
    }

    #[test]
    fn format_packed_buffers_signals_drift_after_mutation() {
        use crate::types::ConFrameBuilder;
        let mut frames = Vec::new();
        for _ in 0..4 {
            let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
            builder.add_atom("Cu", 1.0, 2.0, 3.0, [false; 3], 0, 63.546);
            frames.push(builder.build().unwrap());
        }
        let exact_len = super::format_group_bytes(&[&frames[0]], 1, None, false, false)
            .unwrap()
            .len();
        let lengths = vec![exact_len; 4];
        {
            let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
            let parts =
                super::format_packed_buffers(&refs, &lengths, 2, None, false, false).unwrap();
            let combined: Vec<u8> = parts.into_iter().flatten().collect();
            assert_eq!(combined, super::write_frames_to_vec(&frames).unwrap());
        }
        frames[0].positions.f64_mut_slice().unwrap()[0] = 1.2345678901234567e22;
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let err = super::format_packed_buffers(&refs, &lengths, 2, None, false, false).unwrap_err();
        assert!(super::is_packed_drift(&err));
    }
}

#[cfg(all(test, feature = "parallel"))]
mod parallel_write_bytes {
    use super::{write_frames_to_vec, write_frames_to_vec_with_threads};
    use crate::iterators::frames_from_text;

    fn wide_text(n: usize) -> String {
        let mut text = String::new();
        text.push_str(
            "grid\n{\"con_spec_version\":2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n0 0\n0 0\n1\n",
        );
        text.push_str(&format!("{n}\n63.546\nCu\nCoordinates of Component 1\n"));
        for i in 0..n {
            text.push_str(&format!("{i}.125 0.25 0.5 0 {i}\n"));
        }
        text
    }

    #[test]
    fn parallel_bytes_match_the_serial_writer() {
        let wide = frames_from_text(&wide_text(5000), Some(1)).unwrap();
        let serial = write_frames_to_vec(&wide).unwrap();
        let parallel = write_frames_to_vec_with_threads(&wide, 4, None, false).unwrap();
        assert_eq!(parallel, serial);
        let mut with_vel = wide_text(5000);
        with_vel.push_str("\nCu\nVelocities of Component 1\n");
        for i in 0..5000 {
            with_vel.push_str(&format!("{}.0001 0.0002 -0.0001 0 {i}\n", i % 7));
        }
        let moving = frames_from_text(&with_vel, Some(1)).unwrap();
        let serial = write_frames_to_vec(&moving).unwrap();
        let parallel = write_frames_to_vec_with_threads(&moving, 4, None, false).unwrap();
        assert_eq!(parallel, serial);
        let one = frames_from_text(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/resources/test/cuh2.con"
            ))
            .unwrap()
            .repeat(8),
            Some(1),
        )
        .unwrap();
        let serial = write_frames_to_vec(&one).unwrap();
        let parallel = write_frames_to_vec_with_threads(&one, 4, None, false).unwrap();
        assert_eq!(parallel, serial);
    }

    #[test]
    fn pwrite_matches_the_concatenated_writer() {
        let _scratch = tempfile::tempdir().unwrap();
        let one = frames_from_text(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/resources/test/cuh2.con"
            ))
            .unwrap()
            .repeat(8),
            Some(1),
        )
        .unwrap();
        let serial = write_frames_to_vec(&one).unwrap();
        let refs: Vec<&crate::types::ConFrame> = one.iter().collect();
        let path = _scratch.path().join(format!(
            "readcon-pwrite-{}-{}.con",
            std::process::id(),
            one.len()
        ));
        super::write_frame_refs_to_path(&path, &refs, 4, None, false, false).unwrap();
        let got = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(got, serial);
    }

    #[test]
    fn stamped_pwrite_matches_the_binding_writer() {
        let _scratch = tempfile::tempdir().unwrap();
        let one = frames_from_text(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/resources/test/cuh2.con"
            ))
            .unwrap()
            .repeat(8),
            Some(1),
        )
        .unwrap();
        let mut serial = Vec::new();
        {
            let mut writer = super::ConFrameWriter::new(&mut serial);
            for frame in &one {
                let mut stamped = frame.clone();
                writer.write_frame_binding(&mut stamped).unwrap();
            }
        }
        let refs: Vec<&crate::types::ConFrame> = one.iter().collect();
        let path = _scratch.path().join(format!(
            "readcon-pwrite-bind-{}-{}.con",
            std::process::id(),
            one.len()
        ));
        super::write_frame_refs_to_path(&path, &refs, 4, None, false, true).unwrap();
        let got = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(got, serial);
    }

    /// A same-length rewrite matches a fresh write. The published path keeps
    /// the previous complete file until rename, and that inode becomes the
    /// spare the next rewrite fills.
    #[cfg(unix)]
    #[test]
    fn a_rewrite_matches_a_fresh_write_and_reuses_the_inode() {
        let _scratch = tempfile::tempdir().unwrap();
        use std::os::unix::fs::MetadataExt;
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/cuh2.con"
        ))
        .unwrap();
        let frames = frames_from_text(&text, Some(1)).unwrap();
        let refs: Vec<&crate::types::ConFrame> = vec![&frames[0]; 32];
        let path = _scratch
            .path()
            .join(format!("rc-rewrite-{}.con", std::process::id()));
        let fresh = _scratch
            .path()
            .join(format!("rc-rewrite-fresh-{}.con", std::process::id()));
        super::write_frame_refs_to_path(&fresh, &refs, 8, None, false, true).unwrap();
        let expect = std::fs::read(&fresh).unwrap();
        super::write_frame_refs_to_path(&path, &refs, 1, None, false, true).unwrap();
        let first_ino = std::fs::metadata(&path).unwrap().ino();
        super::rewrite_frame_refs_to_path(&path, &refs, 8, None, false, true, true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), expect);
        let spare = path.with_file_name(format!(
            "{}.rewrite",
            path.file_name().unwrap().to_string_lossy()
        ));
        assert_eq!(
            std::fs::metadata(&spare).unwrap().ino(),
            first_ino,
            "the previous inode is the spare"
        );
        super::rewrite_frame_refs_to_path(&path, &refs, 1, None, false, true, true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), expect);
        assert_eq!(
            std::fs::metadata(&path).unwrap().ino(),
            first_ino,
            "the second rewrite publishes the spare inode"
        );
        // The published name is still the previous bytes if the spare write
        // is what failed. An empty directory component cannot be created.
        let blocked = _scratch
            .path()
            .join(format!("rc-rewrite-missing-{}/out.con", std::process::id()));
        std::fs::write(&path, &expect).unwrap();
        let before = std::fs::read(&path).unwrap();
        let err = super::rewrite_frame_refs_to_path(&blocked, &refs, 1, None, false, true, true);
        assert!(err.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&spare);
        let _ = std::fs::remove_file(&fresh);
    }

    #[cfg(unix)]
    #[test]
    fn dropping_the_spare_leaves_one_file() {
        let _scratch = tempfile::tempdir().unwrap();
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/cuh2.con"
        ))
        .unwrap();
        let frames = frames_from_text(&text, Some(1)).unwrap();
        let refs: Vec<&crate::types::ConFrame> = vec![&frames[0]; 4];
        let path = _scratch
            .path()
            .join(format!("rc-rewrite-drop-{}.con", std::process::id()));
        let fresh = _scratch
            .path()
            .join(format!("rc-rewrite-drop-fresh-{}.con", std::process::id()));
        super::write_frame_refs_to_path(&fresh, &refs, 1, None, false, true).unwrap();
        let expect = std::fs::read(&fresh).unwrap();
        super::write_frame_refs_to_path(&path, &refs, 1, None, false, true).unwrap();
        super::rewrite_frame_refs_to_path(&path, &refs, 1, None, false, true, false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), expect);
        let spare = path.with_file_name(format!(
            "{}.rewrite",
            path.file_name().unwrap().to_string_lossy()
        ));
        assert!(!spare.exists(), "keep_spare false removes the second inode");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&fresh);
    }

    /// Kill the process while the spare is being written. The published
    /// path must still be the previous complete file, not a mix.
    #[cfg(unix)]
    #[test]
    fn a_killed_rewrite_leaves_the_published_file_whole() {
        let _scratch = tempfile::tempdir().unwrap();
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/cuh2.con"
        ))
        .unwrap();
        let frames = frames_from_text(&text, Some(1)).unwrap();
        let n = 8_000usize;
        let refs: Vec<&crate::types::ConFrame> = vec![&frames[0]; n];
        let path = _scratch
            .path()
            .join(format!("rc-rewrite-kill-{}.con", std::process::id()));
        super::write_frame_refs_to_path(&path, &refs, 1, None, false, true).unwrap();
        let original = std::fs::read(&path).unwrap();
        let mut changed = frames[0].clone();
        let x = changed.x_at(0);
        changed.set_x_at(0, x + 0.0001);
        let changed_refs: Vec<&crate::types::ConFrame> = vec![&changed; n];
        let spare = path.with_file_name(format!(
            "{}.rewrite",
            path.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_file(&spare);
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            let _ =
                super::rewrite_frame_refs_to_path(&path, &changed_refs, 1, None, false, true, true);
            std::process::exit(0);
        }
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(30) {
            if spare.exists()
                && std::fs::metadata(&spare)
                    .map(|meta| meta.len() > 65_536)
                    .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        unsafe { libc::kill(pid, libc::SIGKILL) };
        let mut status = 0i32;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(
            libc::WIFSIGNALED(status),
            "the rewrite finished before the kill; status {status}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&spare);
        let hold = path.with_file_name(format!(
            "{}.rewrite-hold",
            path.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_file(&hold);
    }

    #[test]
    fn a_wide_file_write_matches_the_serial_bytes_when_ids_are_not_dense() {
        let _scratch = tempfile::tempdir().unwrap();
        let n = 4096usize;
        let mut text = String::from(
            "grid\n{\"con_spec_version\":2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n0 0\n0 0\n1\n",
        );
        text.push_str(&format!("{n}\n63.546\nCu\nCoordinates of Component 1\n"));
        for i in 0..n {
            text.push_str(&format!("{i}.125 0.25 0.5 0 {}\n", i + 10));
        }
        text.push_str("\nCu\nVelocities of Component 1\n");
        for i in 0..n {
            text.push_str(&format!("{}.0001 0.0002 -0.0001 0 {}\n", i % 7, i + 10));
        }
        let frames = frames_from_text(&text, Some(1)).unwrap();
        let serial = write_frames_to_vec(&frames).unwrap();
        let parallel = write_frames_to_vec_with_threads(&frames, 8, None, false).unwrap();
        assert_eq!(parallel, serial);
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let path = _scratch.path().join(format!(
            "readcon-wide-stream-{}-{n}.con",
            std::process::id()
        ));
        super::write_frame_refs_to_path(&path, &refs, 8, None, false, false).unwrap();
        let got = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(got, serial);
    }

    #[test]
    fn a_mixed_wide_frame_matches_the_serial_parse() {
        let n = 7000usize;
        let mut text = String::from(
            "grid\n{\"con_spec_version\":2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n0 0\n0 0\n2\n",
        );
        text.push_str(&format!("{n} {n}\n63.546 1.008\n"));
        text.push_str("Cu\nCoordinates of Component 1\n");
        for i in 0..n {
            text.push_str(&format!("{i}.125 0.25 0.5 0 {i}\n"));
        }
        text.push_str("H\nCoordinates of Component 2\n");
        for i in 0..n {
            let id = n + i;
            text.push_str(&format!("1.5 2.25 {i}.5 0 {id}\n"));
        }
        assert!(text.len() >= (256 << 10), "frame is {} bytes", text.len());
        let serial = frames_from_text(&text, Some(1)).unwrap();
        let parallel = frames_from_text(&text, Some(8)).unwrap();
        assert_eq!(parallel.len(), 1);
        assert_eq!(parallel[0].atom_data.len(), n * 2);
        assert_eq!(parallel[0].atom_data[0].symbol.as_ref(), "Cu");
        assert_eq!(parallel[0].atom_data[n].symbol.as_ref(), "H");
        assert_eq!(
            parallel[0].atom_data[n].atom_id,
            serial[0].atom_data[n].atom_id
        );
        assert_eq!(parallel, serial);
    }

    #[test]
    fn coordinate_lines_match_the_serial_frame_body() {
        let frames = frames_from_text(&wide_text(32), Some(1)).unwrap();
        let rows = super::frame_coords(&frames[0]).unwrap();
        let lines = super::format_coordinate_lines(&frames[0].atom_data, &rows).unwrap();
        let serial = write_frames_to_vec(&frames).unwrap();
        let text = std::str::from_utf8(&serial).unwrap();
        let marker = "Coordinates of Component 1\n";
        let start = text.find(marker).unwrap() + marker.len();
        assert_eq!(lines, text.as_bytes()[start..]);
    }

    #[test]
    fn pwrite_offsets_follow_an_exclusive_scan() {
        let _scratch = tempfile::tempdir().unwrap();
        let path = _scratch
            .path()
            .join(format!("readcon-pwrite-scan-{}.bin", std::process::id()));
        let parts: [&[u8]; 4] = [b"abc", b"", b"def\n", b"g"];
        super::publish_new(
            &path,
            |err| err,
            |file| super::pwrite_borrowed(file, &parts),
        )
        .unwrap();
        let got = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(got, b"abcdef\ng");
    }

    #[test]
    fn mapped_write_matches_the_serial_write() {
        let _scratch = tempfile::tempdir().unwrap();
        use crate::types::ConFrameBuilder;
        for n in [1usize, 3, 7, 4097, 8191] {
            let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
            for i in 0..n {
                let x = (i % 97) as f64 * 0.125;
                let y = (i % 13) as f64;
                let z = if i % 2 == 0 { i as f64 * 0.001 } else { -0.5 };
                builder.add_atom("Cu", x, y, z, [false, i % 5 == 0, false], i as u64, 63.546);
            }
            let frame = builder.build().expect("frame");
            let serial = super::write_frames_to_vec(std::slice::from_ref(&frame)).expect("serial");
            for workers in [1usize, 2, 3, 8] {
                let path = _scratch.path().join(format!(
                    "readcon-map-{n}-{workers}-{}.con",
                    std::process::id()
                ));
                let mut writer = super::ConFrameWriter::new(Vec::<u8>::new())
                    .parallel_atoms(workers)
                    .map_rows(true);
                writer.stream_file = Some(
                    std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(&path)
                        .expect("create"),
                );
                writer.write_frame(&frame).expect("mapped");
                drop(writer);
                let got = std::fs::read(&path).expect("read");
                let _ = std::fs::remove_file(&path);
                assert_eq!(got, serial, "n={n} workers={workers}");
            }
        }
    }

    fn copper_frame(
        n: usize,
        symbol: &str,
        mass: f64,
        id_at: impl Fn(usize) -> u64,
    ) -> crate::types::ConFrame {
        use crate::types::ConFrameBuilder;
        let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
        for i in 0..n {
            builder.add_atom(
                symbol,
                i as f64 * 0.125,
                0.25,
                0.5,
                [false, false, false],
                id_at(i),
                mass,
            );
        }
        builder.build().expect("frame")
    }

    #[test]
    fn a_binding_header_plus_coordinate_lines_match_the_bound_writer() {
        let frame = copper_frame(4, "Cu", 63.546, |i| i as u64);
        let header = super::wide_frame_header(&frame).expect("header");
        let rows = super::frame_coords(&frame).expect("coords");
        let coords = super::format_coordinate_lines(&frame.atom_data, &rows).expect("coords");
        let mut full = Vec::new();
        {
            let mut writer = super::ConFrameWriter::new(&mut full);
            writer.write_frame_bound(&frame).expect("bound");
            writer.flush().expect("flush");
        }
        let mut got = header.clone();
        got.extend(coords);
        assert_eq!(got, full);
        // The wide-frame harness puts this header on rank 0 and lets every
        // rank format its own atom slice. One, two, four and eight ranks
        // write the same bytes as the one-rank binding writer.
        let frame = copper_frame(8, "Cu", 63.546, |i| i as u64);
        let header = super::wide_frame_header(&frame).expect("header");
        let mut full = Vec::new();
        {
            let mut writer = super::ConFrameWriter::new(&mut full);
            writer.write_frame_bound(&frame).expect("bound");
            writer.flush().expect("flush");
        }
        for ranks in [1usize, 2, 4, 8] {
            let share = frame.atom_data.len() / ranks;
            let mut split = header.clone();
            for rank in 0..ranks {
                let slice = &frame.atom_data[rank * share..(rank + 1) * share];
                let rows = super::frame_coords(&frame).expect("coords");
                split.extend(
                    super::format_coordinate_lines(
                        slice,
                        &rows[rank * share * 3..(rank + 1) * share * 3],
                    )
                    .expect("slice"),
                );
            }
            assert_eq!(split, full, "ranks {ranks}");
        }
    }

    #[test]
    fn two_wide_frames_on_two_threads_keep_up_with_one_frame() {
        let _scratch = tempfile::tempdir().unwrap();
        let n = 200_000usize;
        let one = copper_frame(n, "Cu", 63.546, |i| i as u64);
        let frames = [one.clone(), one.clone()];
        let refs: Vec<&crate::types::ConFrame> = frames.iter().collect();
        let serial = super::write_frames_to_vec(&frames).expect("serial");
        let path = _scratch
            .path()
            .join(format!("readcon-weak-write-{}.con", std::process::id()));
        super::write_frame_refs_to_path(&path, &refs, 2, None, false, false).expect("parallel");
        let got = std::fs::read(&path).expect("read");
        let _ = std::fs::remove_file(&path);
        assert_eq!(got, serial);
    }

    #[test]
    fn parallel_write_rejects_an_id_repeated_in_another_type() {
        let _scratch = tempfile::tempdir().unwrap();
        use crate::types::ConFrameBuilder;
        let n = 4096usize;
        let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
        for i in 0..n {
            builder.add_atom(
                "Cu",
                i as f64 * 0.125,
                0.25,
                0.5,
                [false, false, false],
                i as u64,
                63.546,
            );
        }
        for i in 0..n {
            builder.add_atom(
                "H",
                i as f64 * 0.125,
                1.5,
                0.5,
                [false, false, false],
                i as u64,
                1.008,
            );
        }
        let frame = builder.build().expect("frame");
        let serial = write_frames_to_vec(std::slice::from_ref(&frame));
        let parallel =
            write_frames_to_vec_with_threads(std::slice::from_ref(&frame), 4, None, false);
        assert!(serial.is_err(), "serial writer accepted a repeated id");
        assert!(parallel.is_err(), "parallel writer accepted a repeated id");
        let path = _scratch
            .path()
            .join(format!("readcon-repeat-id-{}.con", std::process::id()));
        std::fs::write(&path, b"keep").unwrap();
        let refs = [&frame];
        let err = super::write_frame_refs_to_path(&path, &refs, 4, None, false, false);
        assert!(err.is_err(), "path write accepted a repeated id");
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_failed_later_group_leaves_the_previous_file() {
        let _scratch = tempfile::tempdir().unwrap();
        let good = copper_frame(2, "Cu", 63.546, |i| i as u64);
        let bad = copper_frame(2, "Cu", 63.546, |_| 0);
        let path = _scratch
            .path()
            .join(format!("readcon-group-fail-{}.con", std::process::id()));
        std::fs::write(&path, b"keep").unwrap();
        let refs = [&good, &bad];
        let err = super::write_frame_refs_to_path(&path, &refs, 4, None, false, false);
        assert!(err.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn mapped_decimal_lines_match_the_serial_writer() {
        let _scratch = tempfile::tempdir().unwrap();
        let frame = copper_frame(64, "Cu", 63.546, |i| i as u64);
        let frames = [frame];
        let serial = write_frames_to_vec_with_threads(&frames, 1, Some(40), false).unwrap();
        let path = _scratch
            .path()
            .join(format!("readcon-long-line-{}.con", std::process::id()));
        let mut writer = super::ConFrameWriter::with_precision(Vec::<u8>::new(), 40)
            .parallel_atoms(4)
            .map_rows(true);
        writer.stream_file = Some(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .unwrap(),
        );
        writer.write_frame(&frames[0]).unwrap();
        drop(writer);
        let got = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(got, serial);
    }

    #[test]
    fn a_rejected_spread_does_not_keep_the_reserved_file() {
        let _scratch = tempfile::tempdir().unwrap();
        use crate::types::ConFrameBuilder;
        let n = 4096usize;
        let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
        for i in 0..n {
            builder.add_atom(
                "Cu",
                i as f64 * 0.125,
                0.25,
                0.5,
                [false, false, false],
                i as u64,
                63.546,
            );
        }
        builder.with_spread([0.0, 0.0, 0.0]);
        let mut frame = builder.build().expect("frame");
        frame.atom_data[0].set_spread(Some([-1.0, 0.0, 0.0]));
        let path = _scratch
            .path()
            .join(format!("readcon-spread-fail-{}.con", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let mut writer = super::ConFrameWriter::new(Vec::<u8>::new())
            .parallel_atoms(4)
            .map_rows(true)
            .mapped_file(file);
        let err = writer.write_frame(&frame);
        drop(writer);
        assert!(err.is_err());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn overlapped_pwrite_does_not_keep_bytes_past_the_frame() {
        use std::io::{Seek, Write};
        let frame = copper_frame(4096, "Cu", 63.546, |i| i as u64);
        let serial = write_frames_to_vec(std::slice::from_ref(&frame)).unwrap();
        let path = std::env::current_dir()
            .unwrap()
            .join(format!("readcon-pwrite-tail-{}.con", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.write_all(&vec![b'Z'; serial.len() + 64]).unwrap();
        file.seek(std::io::SeekFrom::Start(0)).unwrap();
        let workers = super::physical_cores().max(2);
        let mut writer = super::ConFrameWriter::new(Vec::<u8>::new())
            .parallel_atoms(workers)
            .mapped_file(file);
        writer.write_frame(&frame).unwrap();
        drop(writer);
        let got = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(got, serial);
    }
}

#[cfg(test)]
mod gzip_stream_memory {
    use super::ConFrameWriter;
    use crate::iterators::{frames_from_text, read_all_frames};

    fn parsed_frame() -> crate::types::ConFrame {
        let mut text = String::from(
            "grid\n{\"con_spec_version\":2,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"}}\n20 20 20\n90 90 90\n0 0\n0 0\n1\n48\n63.546\nCu\nCoordinates of Component 1\n",
        );
        for i in 0..48 {
            text.push_str(&format!("0.{i} 1 2 0 {i}\n"));
        }
        frames_from_text(&text, Some(1)).unwrap().remove(0)
    }

    /// A streaming gzip rewrite must not pin a metadata map on every frame.
    ///
    /// The map is about a kilobyte and stays reachable on the frame. Four
    /// thousand frames keep several megabytes after the writer is gone, which
    /// is what pushed a 20k-frame rewrite past the 8 MiB high-water budget.
    /// Isolated measurements of that rewrite: 26 MiB high-water and 30 MB
    /// committed before, 4 MiB high-water and 5.5 MB committed after (the
    /// deflate arena, flat in the frame count).
    #[cfg_attr(miri, ignore = "slow under Miri: superlinear in frame count")]
    #[test]
    fn parsed_frames_gzip_write_drops_the_metadata_maps() {
        let _scratch = tempfile::tempdir().unwrap();
        let frames = vec![parsed_frame(); 4000];
        assert!(
            frames
                .iter()
                .all(|frame| !frame.header.metadata.has_cached_map())
        );
        let path = _scratch.path().join(format!(
            "readcon-gzip-peak-{}-{}.con.gz",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let mut writer = ConFrameWriter::from_path_gzip(&path).unwrap();
            for frame in &frames {
                writer.write_frame(frame).unwrap();
            }
            writer.flush().unwrap();
        }
        let cached = frames
            .iter()
            .filter(|frame| frame.header.metadata.has_cached_map())
            .count();
        assert_eq!(
            cached, 0,
            "the write retained {cached} metadata maps; each is about a kilobyte"
        );
        let back = read_all_frames(&path).unwrap();
        assert_eq!(back.len(), frames.len());
        assert_eq!(back[0].atom_data.len(), 48);
        assert_eq!(back[0].atom_data[3].atom_id, 3);
        assert_eq!(back[17].atom_data[0].symbol.as_ref(), "Cu");
        let _ = std::fs::remove_file(&path);
    }

    /// Lattice vectors live on the metadata line. Reading them must not pin
    /// the parsed map, and a later keyed lookup still sees the same matrix.
    #[test]
    fn lattice_line_overrides_box_lengths_and_can_be_reread_from_the_cache() {
        let _scratch = tempfile::tempdir().unwrap();
        let text = "\
grid
{\"con_spec_version\":2,\"lattice_vectors\":[[10,0,0],[0,20,0],[0,0,30]]}
5 5 5
90 90 90
0 0
0 0
1
1
1.0
Cu
Coordinates of Component 1
0 0 0 0 1
";
        let frame = frames_from_text(text, Some(1)).unwrap().remove(0);
        assert!(!frame.header.metadata.has_cached_map());
        let vecs = frame.header.lattice_vectors().unwrap();
        assert_eq!(vecs, [[10.0, 0.0, 0.0], [0.0, 20.0, 0.0], [0.0, 0.0, 30.0]]);
        assert!(
            !frame.header.metadata.has_cached_map(),
            "reading lattice vectors cached the whole metadata map"
        );
        let path = _scratch
            .path()
            .join(format!("readcon-lattice-line-{}.con", std::process::id()));
        {
            let mut writer = ConFrameWriter::from_path(&path).unwrap();
            writer.write_frame(&frame).unwrap();
            writer.flush().unwrap();
        }
        let back = read_all_frames(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(back[0].header.boxl, [10.0, 20.0, 30.0]);
        assert!(frame.header.metadata.get("lattice_vectors").is_some());
        assert!(frame.header.metadata.has_cached_map());
        assert_eq!(frame.header.lattice_vectors().unwrap()[1][1], 20.0);
    }

    /// Five different lines share one small cache. Each lookup still answers
    /// that line, and none of the frames grows its own map.
    #[test]
    fn repeated_lattice_lookups_share_a_bounded_cache() {
        let mut frames = Vec::new();
        for side in [10.0, 11.0, 12.0, 13.0, 14.0] {
            let text = format!(
                "grid\n{{\"con_spec_version\":2,\"lattice_vectors\":[[{side},0,0],[0,{side},0],[0,0,{side}]]}}\n5 5 5\n90 90 90\n0 0\n0 0\n1\n1\n1.0\nCu\nCoordinates of Component 1\n0 0 0 0 1\n"
            );
            frames.push(frames_from_text(&text, Some(1)).unwrap().remove(0));
        }
        for _ in 0..2 {
            for (index, frame) in frames.iter().enumerate() {
                let side = 10.0 + index as f64;
                let vecs = frame.header.lattice_vectors().unwrap();
                assert_eq!(vecs[0][0], side);
                assert_eq!(vecs[2][2], side);
                assert!(!frame.header.metadata.has_cached_map());
            }
        }
        // The last line is at the front. An older line is still cached
        // behind it, and a freshly parsed copy of the front line is a
        // content hit rather than a shared allocation.
        let older = frames[1].header.lattice_vectors().unwrap();
        assert_eq!(older[0][0], 11.0);
        let text = "\
grid
{\"con_spec_version\":2,\"lattice_vectors\":[[14,0,0],[0,14,0],[0,0,14]]}
5 5 5
90 90 90
0 0
0 0
1
1
1.0
Cu
Coordinates of Component 1
0 0 0 0 1
";
        let twin = frames_from_text(text, Some(1)).unwrap().remove(0);
        assert_eq!(twin.header.lattice_vectors().unwrap()[0][0], 14.0);
        assert!(!twin.header.metadata.has_cached_map());
    }

    /// Each thread keeps its own metadata-line cache. Concurrent lookups of
    /// different lines must not observe another thread's lattice.
    #[test]
    fn lattice_lookups_from_several_threads_keep_their_own_lines() {
        let frames: Vec<_> = (1..17)
            .map(|side| {
                let text = format!(
                    "grid\n{{\"con_spec_version\":2,\"lattice_vectors\":[[{side},0,0],[0,{side},0],[0,0,{side}]]}}\n5 5 5\n90 90 90\n0 0\n0 0\n1\n1\n1.0\nCu\nCoordinates of Component 1\n0 0 0 0 1\n"
                );
                frames_from_text(&text, Some(1)).unwrap().remove(0)
            })
            .collect();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..8 {
                        for (index, frame) in frames.iter().enumerate() {
                            let side = 1.0 + index as f64;
                            let vecs = frame.header.lattice_vectors().unwrap();
                            assert_eq!(vecs[0][0], side);
                            assert_eq!(vecs[1][1], side);
                            assert_eq!(vecs[2][2], side);
                        }
                    }
                });
            }
        });
    }
}

/// A version 2 file that names only units.time still rewrites.
#[cfg(test)]
mod binding_units {
    use crate::iterators::frames_from_text;

    #[test]
    fn version_2_time_label_rewrites_at_major_4() {
        let text = "\
title
{\"con_spec_version\":2,\"units\":{\"time\":\"fs\"},\"sections\":[\"velocities\"]}
10 10 10
90 90 90
0 0
0 0 0
1
1
1.0
H
Coordinates of Component 1
1 2 3 0 0

H
Velocities of Component 1
0.1 0.2 0.3 0 0
";
        let read = frames_from_text(text, Some(1)).unwrap();
        let mut bytes = Vec::new();
        {
            let mut writer = super::ConFrameWriter::new(&mut bytes);
            writer.write_frame_bound(&read[0]).unwrap();
            writer.flush().unwrap();
        }
        let written = String::from_utf8(bytes).unwrap();
        let again = frames_from_text(&written, Some(1)).unwrap();
        assert_eq!(again[0].header.spec_version, crate::CON_SPEC_VERSION);
        assert_eq!(again[0].header.length_unit(), Some("angstrom"));
        assert_eq!(again[0].header.unit_for("energy"), Some("eV"));
        assert_eq!(
            again[0].header.unit_for("time"),
            Some(crate::units::NATURAL_TIME_UNIT)
        );
        assert_eq!(
            again[0].atom_data[0].velocity(),
            read[0].atom_data[0].velocity()
        );
    }

    #[test]
    fn multi_frame_stream_writer_reuses_scratch_capacity() {
        let mut builder =
            crate::types::ConFrameBuilder::new([25.0, 25.0, 25.0], [90.0, 90.0, 90.0]);
        for i in 0..2_000usize {
            builder.add_atom(
                "Cu",
                (i % 20) as f64 * 1.125,
                ((i / 20) % 20) as f64 * 1.25,
                (i / 400) as f64 * 1.5,
                [i % 5 == 0, false, false],
                i as u64,
                63.546,
            );
        }
        let mut frame = builder.build().unwrap();
        frame.header.spec_version = 2;
        for (i, atom) in frame.atom_data.iter_mut().enumerate() {
            atom.set_velocity(Some([0.29, -0.14, (i % 100) as f64 * 0.000125]));
        }
        let mut sink = Vec::new();
        let mut writer = super::ConFrameWriter::new(&mut sink);
        writer.write_frame(&frame).unwrap();
        let cap_after_first = writer.scratch.capacity();
        writer.write_frame(&frame).unwrap();
        writer.write_frame(&frame).unwrap();
        assert_eq!(writer.scratch.capacity(), cap_after_first);
        writer.flush().unwrap();
        drop(writer);
        let parsed = frames_from_text(&String::from_utf8(sink).unwrap(), Some(1)).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[2].atom_data[0].velocity(), Some([0.29, -0.14, 0.0]));
    }

    #[test]
    fn serial_wide_convel_write_matches_exact_tail_and_round_trips() {
        let mut builder =
            crate::types::ConFrameBuilder::new([60.0, 60.0, 60.0], [90.0, 90.0, 90.0]);
        for i in 0..5_000usize {
            let x = if i % 7 == 0 {
                -0.0
            } else if i % 3 == 0 {
                (i % 50) as f64
            } else {
                i as f64 * 0.123456 - 50.29
            };
            let y = (i % 97) as f64 * 0.14 - 3.12345678;
            let z = (i % 31) as f64 * 1.5;
            builder.add_atom(
                "Cu",
                x,
                y,
                z,
                [i % 2 == 0, i % 3 == 0, i % 5 == 0],
                i as u64,
                63.546,
            );
        }
        let mut frame = builder.build().unwrap();
        frame.header.spec_version = 2;
        for (i, atom) in frame.atom_data.iter_mut().enumerate() {
            atom.set_velocity(Some([
                (i % 41) as f64 * 0.29 - 2.0,
                if i % 11 == 0 {
                    -0.0
                } else {
                    -(i as f64) * 0.000125
                },
                (i % 19) as f64 * 0.12345678,
            ]));
        }
        let serial = super::write_frames_to_vec(std::slice::from_ref(&frame)).unwrap();
        let threaded =
            super::write_frames_to_vec_with_threads(std::slice::from_ref(&frame), 2, None, false)
                .unwrap();
        assert_eq!(serial, threaded);

        let mut ryu = ryu::Buffer::new();
        let mut slots_fast = [super::FmtSlot::new(); 3];
        let mut slots_tail = [super::FmtSlot::new(); 3];
        let mut fast_buf = Vec::with_capacity(256);
        super::push_xyz_line(
            &mut fast_buf,
            &mut ryu,
            &mut slots_fast,
            [-0.29, 0.12345678, -0.0],
            super::FloatFormat::RoundTrip,
            5,
            u64::MAX,
        );
        let mut tail_buf = Vec::with_capacity(fast_buf.len());
        let cap_exact = tail_buf.capacity();
        assert!(cap_exact < 128);
        super::push_xyz_line(
            &mut tail_buf,
            &mut ryu,
            &mut slots_tail,
            [-0.29, 0.12345678, -0.0],
            super::FloatFormat::RoundTrip,
            5,
            u64::MAX,
        );
        assert_eq!(tail_buf, fast_buf);
        assert_eq!(tail_buf.capacity(), cap_exact);
    }

    #[test]
    fn encode_fixed_decimal_agrees_with_ryu_across_scales() {
        let mut cases = vec![
            0.0,
            -0.0,
            f64::MIN_POSITIVE,
            1e-6,
            1e-5,
            1e-4,
            0.1,
            0.14,
            0.29,
            0.125,
            0.123456,
            0.1234567,
            0.12345678,
            -0.29,
            1_048_575.999999,
            1_048_576.0,
            1_048_576.000001,
            8_589_934_591.999998,
            8_589_934_592.0,
            8_589_934_592.125,
            4_503_599_627_370_496.0,
            9_007_199_254_740_992.0,
            1e15,
            9_999_999_999_999_998.0,
        ];
        for k in 0..2000u64 {
            cases.push(k as f64 * 0.000001);
            cases.push(k as f64 * 0.01);
            cases.push(1_048_575.0 + k as f64 * 0.000001);
        }
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let v = f64::from_bits(state);
            if v.is_finite() {
                cases.push(v);
            }
        }
        let mut out = [0u8; 32];
        let mut ryu = ryu::Buffer::new();
        for v in cases {
            if let Some(n) = super::encode_fixed_decimal(v, &mut out) {
                assert_eq!(&out[..n], ryu.format_finite(v).as_bytes(), "v={v:?}");
            }
        }
    }
}
