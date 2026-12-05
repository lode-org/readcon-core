//! Chemfiles → CON conversion.
//!
//! Real implementation requires the `chemfiles` Cargo feature (links libchemfiles).
//! Without it, path/memory helpers are still present and return
//! [`ChemfilesImportError::FeatureDisabled`] so call sites compile uniformly.
//!
//! After a successful read, numbers are in chemfiles internal units
//! (Å, Å/ps, amu, degrees). Import stamps those onto CON line-2 `units`
//! (`time` is `ps`, not the CON-native default `fs`).

use std::path::PathBuf;

/// Options for a chemfiles trajectory read (`read_step`, topology file, stride).
#[derive(Clone, Debug)]
pub struct ChemfilesReadOpts {
    /// First step to keep (inclusive, 0-based). Maps to `Trajectory::read_step`.
    pub start: usize,
    /// Stride between kept steps. Must be `>= 1`.
    pub step: usize,
    /// Exclusive end step. `None` means `nsteps`.
    pub stop: Option<usize>,
    /// Force a chemfiles format name (`"XYZ"`, `"PDB"`, `"GRO"`, …).
    /// Empty / `None` lets chemfiles guess from the path.
    pub format: Option<String>,
    /// Optional topology file (`Trajectory::set_topology_file`).
    pub topology: Option<PathBuf>,
    /// Format for [`Self::topology`] (`set_topology_with_format`). Empty = guess.
    pub topology_format: Option<String>,
    /// Call chemfiles `guess_bonds` when the frame has no topology bonds.
    pub guess_bonds: bool,
}

impl Default for ChemfilesReadOpts {
    fn default() -> Self {
        Self {
            start: 0,
            step: 1,
            stop: None,
            format: None,
            topology: None,
            topology_format: None,
            guess_bonds: false,
        }
    }
}

impl ChemfilesReadOpts {
    /// Effective stride. Rejects `step == 0`.
    pub fn stride(&self) -> Result<usize, String> {
        if self.step == 0 {
            Err("chemfiles read stride must be >= 1".into())
        } else {
            Ok(self.step)
        }
    }
}

/// Most workers an explicit count starts for a wide chemfiles species scan.
///
/// Each worker is its own OS thread. A failed spawn panics, and a panic
/// through the C ABI aborts the process.
#[cfg(any(test, feature = "chemfiles"))]
const CHEMFILES_SCAN_MAX_THREADS: usize = 64;

/// Workers for a wide chemfiles species scan.
///
/// `Some(n)` with `n >= 1` is that many workers, at most
/// [`CHEMFILES_SCAN_MAX_THREADS`], so an explicit 1 stays serial. `None`
/// and `Some(0)` use `machine_threads` clamped to `1..=8`.
#[cfg(any(test, feature = "chemfiles"))]
fn resolve_chemfiles_threads(n_threads: Option<usize>, machine_threads: usize) -> usize {
    if let Some(count) = n_threads.filter(|count| *count >= 1) {
        count.min(CHEMFILES_SCAN_MAX_THREADS)
    } else {
        machine_threads.clamp(1, 8)
    }
}

/// [`resolve_chemfiles_threads`] with this process's `available_parallelism`.
#[cfg(feature = "chemfiles")]
fn chemfiles_scan_threads(n_threads: Option<usize>) -> usize {
    let machine = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    resolve_chemfiles_threads(n_threads, machine)
}

/// Chemfiles internal unit system after a successful read
/// (<https://chemfiles.org/chemfiles/latest/overview.html#units>).
///
/// Positions and cell lengths are Ångström, velocities are Å/ps, masses
/// are amu. Energy is the CON v3 required key; chemfiles does not convert
/// energies, so this object uses the CON default `eV`.
pub fn chemfiles_internal_units_json() -> serde_json::Value {
    serde_json::json!({
        "length": "angstrom",
        "energy": "eV",
        "mass": "amu",
        "time": "ps"
    })
}

#[cfg(feature = "chemfiles")]
#[path = "chemfiles_import_imp.rs"]
mod imp;

#[cfg(feature = "chemfiles")]
pub use imp::*;

#[cfg(not(feature = "chemfiles"))]
mod stubs {
    use std::fmt;
    use std::path::Path;

    use crate::types::ConFrame;

    /// Prefix for unmapped chemfiles frame properties in CON metadata.
    pub const CHEMFILES_EXTRA_PREFIX: &str = "chemfiles::";
    /// Per-atom property bag key in frame metadata.
    pub const CHEMFILES_ATOM_PROPS_KEY: &str = "chemfiles_atom_properties";
    /// Display names in chemfiles / `atom_id` order.
    pub const CHEMFILES_ATOM_NAMES_KEY: &str = "chemfiles_atom_names";
    /// Atomic types in chemfiles / `atom_id` order.
    pub const CHEMFILES_ATOM_TYPES_KEY: &str = "chemfiles_atom_types";
    /// Residue list (`name`, optional `id`, remapped `atoms`) from chemfiles topology.
    pub const CHEMFILES_RESIDUES_KEY: &str = "chemfiles_residues";
    /// Provenance object for chemfiles internal units (length/velocity/angle/mass).
    pub const CHEMFILES_UNIT_SYSTEM_KEY: &str = "chemfiles::unit_system";

    /// Errors from chemfiles I/O or conversion (or missing feature).
    #[derive(Debug)]
    pub enum ChemfilesImportError {
        /// Atom / property count mismatch or other structural problem.
        InvalidFrame(String),
        /// A NaN or infinite cell length or angle.
        NonFiniteValue(crate::error::ParseError),
        /// I/O while reading a trajectory path.
        Io(std::io::Error),
        /// This build was compiled without the `chemfiles` Cargo feature.
        FeatureDisabled,
    }

    impl fmt::Display for ChemfilesImportError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                ChemfilesImportError::InvalidFrame(msg) => {
                    write!(f, "invalid chemfiles frame: {msg}")
                }
                ChemfilesImportError::NonFiniteValue(e) => {
                    write!(f, "invalid chemfiles frame: {e}")
                }
                ChemfilesImportError::Io(e) => write!(f, "I/O error: {e}"),
                ChemfilesImportError::FeatureDisabled => write!(
                    f,
                    "chemfiles support is not enabled in this build; rebuild with `--features chemfiles` \
(Python: `maturin develop --features python,chemfiles` or install the `chemfiles` extra from source — see docs)"
                ),
            }
        }
    }

    impl std::error::Error for ChemfilesImportError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            match self {
                ChemfilesImportError::Io(e) => Some(e),
                ChemfilesImportError::NonFiniteValue(e) => Some(e),
                ChemfilesImportError::InvalidFrame(_) | ChemfilesImportError::FeatureDisabled => {
                    None
                }
            }
        }
    }

    impl From<std::io::Error> for ChemfilesImportError {
        fn from(e: std::io::Error) -> Self {
            ChemfilesImportError::Io(e)
        }
    }

    fn disabled<T>() -> Result<T, ChemfilesImportError> {
        Err(ChemfilesImportError::FeatureDisabled)
    }

    /// Open a trajectory with chemfiles and convert every step to [`ConFrame`].
    ///
    /// Stub without the `chemfiles` feature — always returns [`ChemfilesImportError::FeatureDisabled`].
    pub fn con_frames_from_trajectory_path<P: AsRef<Path>>(
        _path: P,
    ) -> Result<Vec<ConFrame>, ChemfilesImportError> {
        disabled()
    }

    /// Read the first frame from a trajectory path.
    ///
    /// Stub without the `chemfiles` feature — always returns [`ChemfilesImportError::FeatureDisabled`].
    pub fn con_frame_from_trajectory_path<P: AsRef<Path>>(
        _path: P,
    ) -> Result<ConFrame, ChemfilesImportError> {
        disabled()
    }

    /// Read a trajectory from an in-memory buffer (chemfiles memory reader).
    ///
    /// Stub without the `chemfiles` feature — always returns [`ChemfilesImportError::FeatureDisabled`].
    pub fn con_frames_from_memory(
        _data: &str,
        _format: &str,
    ) -> Result<Vec<ConFrame>, ChemfilesImportError> {
        disabled()
    }

    /// Same as [`con_frames_from_trajectory_path`] with skip / stride / topology.
    pub fn con_frames_from_trajectory_path_with<P: AsRef<std::path::Path>>(
        _path: P,
        _opts: &super::ChemfilesReadOpts,
    ) -> Result<Vec<ConFrame>, ChemfilesImportError> {
        disabled()
    }

    /// [`con_frames_from_trajectory_path_with`] with a worker count.
    ///
    /// Stub without the `chemfiles` feature — always returns [`ChemfilesImportError::FeatureDisabled`].
    pub fn con_frames_from_trajectory_path_with_threads<P: AsRef<std::path::Path>>(
        _path: P,
        _opts: &super::ChemfilesReadOpts,
        _n_threads: Option<usize>,
    ) -> Result<Vec<ConFrame>, ChemfilesImportError> {
        disabled()
    }

    /// Same as [`con_frames_from_memory`] with skip / stride / `guess_bonds`.
    pub fn con_frames_from_memory_with(
        _data: &str,
        _format: &str,
        _opts: &super::ChemfilesReadOpts,
    ) -> Result<Vec<ConFrame>, ChemfilesImportError> {
        disabled()
    }

    /// Read step `index` via chemfiles `Trajectory::read_step`.
    pub fn con_frame_from_trajectory_path_nth<P: AsRef<std::path::Path>>(
        _path: P,
        _index: usize,
    ) -> Result<ConFrame, ChemfilesImportError> {
        disabled()
    }

    /// Number of steps in a chemfiles trajectory (`Trajectory::nsteps`).
    pub fn nsteps_from_trajectory_path<P: AsRef<std::path::Path>>(
        _path: P,
    ) -> Result<usize, ChemfilesImportError> {
        disabled()
    }

    /// Whether this build linked libchemfiles and implements import/selection.
    pub const fn chemfiles_enabled() -> bool {
        false
    }
}

#[cfg(not(feature = "chemfiles"))]
pub use stubs::*;

#[cfg(feature = "chemfiles")]
/// Whether this build linked libchemfiles and implements import/selection.
pub const fn chemfiles_enabled() -> bool {
    true
}

#[cfg(test)]
mod stub_tests {
    use super::*;

    #[test]
    fn chemfiles_enabled_matches_feature() {
        assert_eq!(chemfiles_enabled(), cfg!(feature = "chemfiles"));
    }

    #[cfg(not(feature = "chemfiles"))]
    #[test]
    fn trajectory_path_stub_is_feature_disabled() {
        let err = con_frame_from_trajectory_path("nope.xyz").unwrap_err();
        assert!(matches!(err, ChemfilesImportError::FeatureDisabled));
        let msg = err.to_string();
        assert!(msg.contains("chemfiles"), "{msg}");
        let err = nsteps_from_trajectory_path("nope.xyz").unwrap_err();
        assert!(matches!(err, ChemfilesImportError::FeatureDisabled));
        let err = con_frame_from_trajectory_path_nth("nope.xyz", 1).unwrap_err();
        assert!(matches!(err, ChemfilesImportError::FeatureDisabled));
        let err = con_frames_from_trajectory_path_with_threads(
            "nope.xyz",
            &ChemfilesReadOpts::default(),
            Some(1),
        )
        .unwrap_err();
        assert!(matches!(err, ChemfilesImportError::FeatureDisabled));
    }

    /// `Some(1)` must stay 1 when the machine default is wider than one worker.
    /// Ignoring the request and clamping `available_parallelism` returns 8.
    #[test]
    fn explicit_one_chemfiles_thread_is_serial() {
        assert_eq!(resolve_chemfiles_threads(Some(1), 8), 1);
        assert_eq!(resolve_chemfiles_threads(None, 8), 8);
        assert_eq!(resolve_chemfiles_threads(None, 32), 8);
        assert_eq!(resolve_chemfiles_threads(None, 0), 1);
        assert_eq!(resolve_chemfiles_threads(Some(0), 4), 4);
        assert_eq!(resolve_chemfiles_threads(Some(3), 8), 3);
        assert_eq!(resolve_chemfiles_threads(Some(64), 8), 64);
        assert_eq!(resolve_chemfiles_threads(Some(65), 8), 64);
        assert_eq!(resolve_chemfiles_threads(Some(usize::MAX), 8), 64);
    }

    #[test]
    fn chemfiles_internal_units_are_angstrom_ps() {
        let u = chemfiles_internal_units_json();
        assert_eq!(u["length"], "angstrom");
        assert_eq!(u["time"], "ps");
        assert_eq!(u["mass"], "amu");
        assert_eq!(u["energy"], "eV");
    }
}
