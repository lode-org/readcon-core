#ifndef READCON_PLUS_PLUS_H
#define READCON_PLUS_PLUS_H

#pragma once

// readcon-core C++ wrapper. Header-only RAII layer over the C API in
// readcon-core.h. Requires C++17 (uses std::optional, std::filesystem,
// and structured bindings).
#if defined(__cplusplus) && __cplusplus < 201703L
#error "readcon-core.hpp requires C++17 or later"
#endif

#include <algorithm>
#include <array>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <iterator>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

#include "readcon-core.h"
#include "readcon-core-version.h"

namespace readcon {

/**
 * @brief C++ representation of a single atom's core data.
 *
 * Velocity and force components are exposed as a single
 * `std::optional<std::array<double, 3>>` each, matching the Rust
 * `AtomDatum::velocity` / `AtomDatum::force` shape. The legacy
 * per-axis fields (`vx`, `vy`, ..., `has_velocity`, ...) are still
 * present for backward compatibility with existing C++ consumers and
 * are kept in sync on construction.
 */
struct Atom {
    uint64_t atomic_number;
    double x;
    double y;
    double z;
    uint64_t atom_id;
    double mass;
    /// Legacy aggregate fixed flag. True when any axis is fixed.
    /// Prefer `fixed_x`/`fixed_y`/`fixed_z` or `fixed_mask()`.
    [[deprecated("Use fixed_x/fixed_y/fixed_z or fixed_mask() instead")]]
    bool is_fixed;
    bool fixed_x;
    bool fixed_y;
    bool fixed_z;
    [[deprecated("Use velocity() (returns std::optional) instead")]]
    double vx;
    [[deprecated("Use velocity() (returns std::optional) instead")]]
    double vy;
    [[deprecated("Use velocity() (returns std::optional) instead")]]
    double vz;
    [[deprecated("Use velocity() (returns std::optional) instead")]]
    bool has_velocity;
    [[deprecated("Use force() (returns std::optional) instead")]]
    double fx;
    [[deprecated("Use force() (returns std::optional) instead")]]
    double fy;
    [[deprecated("Use force() (returns std::optional) instead")]]
    double fz;
    [[deprecated("Use force() (returns std::optional) instead")]]
    bool has_forces;
    /// Per-atom energy contribution; meaningful only when `has_energy`
    /// is true. Mirrors `Rust AtomDatum::energy`.
    double energy;
    bool has_energy;

    std::array<bool, 3> fixed_mask() const {
        return {fixed_x, fixed_y, fixed_z};
    }

    /// Velocity vector if present, else std::nullopt.
    std::optional<std::array<double, 3>> velocity() const {
        // Suppress the deprecation warning for the internal conversion;
        // public callers reaching the legacy fields directly will still
        // see it.
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
#endif
        if (has_velocity)
            return std::array<double, 3>{vx, vy, vz};
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic pop
#endif
        return std::nullopt;
    }

    /// Force vector if present, else std::nullopt.
    std::optional<std::array<double, 3>> force() const {
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
#endif
        if (has_forces)
            return std::array<double, 3>{fx, fy, fz};
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic pop
#endif
        return std::nullopt;
    }

    /// Per-atom energy contribution if the file declared an
    /// `"energies"` section, else std::nullopt.
    std::optional<double> energy_value() const {
        if (has_energy)
            return energy;
        return std::nullopt;
    }
};

// Forward declarations
class ConFrame;
class ConFrameWriter;
class ConFrameBuilder;
class SelectionResult;

/**
 * @brief Optional frame topology bond (`metadata["bonds"]` entry).
 *
 * Indices are 0-based into `atom_data` order (not `atom_id`). Optional `order`
 * mirrors chemfiles bond orders when known (1=single, 2=double, ...).
 */
struct Bond {
    uint32_t i = 0;
    uint32_t j = 0;
    std::optional<int32_t> order;
};

/**
 * @brief An iterator for lazily reading frames from a .con file.
 *
 * This class provides a C++-idiomatic way to iterate over frames in a file.
 * It implements the necessary methods to be used in a range-based for loop.
 *
 * Example:
 *
 * readcon::ConFrameIterator frames("path/to/file.con");
 * for (auto&& frame : frames) { // Use && to allow moving
 * // use frame
 * }
 */
class ConFrameIterator {
  public:
    /**
     * @brief The nested iterator class that conforms to C++ iterator concepts.
     */
    class Iterator {
      public:
        using iterator_category = std::input_iterator_tag;
        using value_type = ConFrame;
        using difference_type = std::ptrdiff_t;
        using pointer = ConFrame *;
        using reference = ConFrame &;

        /** @brief Dereference operator to get the current frame. */
        reference operator*();
        /** @brief Member access operator. */
        pointer operator->();
        /** @brief Pre-increment operator to advance to the next frame. */
        Iterator &operator++();
        /** @brief Equality. Both iterators are equal when both reference the
         *  same iterator handle and both have an empty current frame
         *  (the post-end / sentinel state). */
        bool operator==(const Iterator &other) const;
        /** @brief Comparison operator to check for the end of the iteration. */
        bool operator!=(const Iterator &other) const;

      private:
        friend class ConFrameIterator;
        explicit Iterator(CConFrameIterator *iterator_ptr);
        void fetch_next_frame();
        CConFrameIterator *iterator_ptr_ = nullptr;
        std::unique_ptr<ConFrame> current_frame_;
    };

    /**
     * @brief Constructs a frame iterator from a file path.
     * @param path The path to the .con file.
     * @throws std::runtime_error if the file cannot be opened.
     */
    explicit ConFrameIterator(const std::filesystem::path &path);

    /// Skip one frame without parsing atoms. False at EOF.
    bool forward() {
        if (!iterator_ptr_)
            return false;
        return con_frame_iterator_forward(iterator_ptr_.get()) ==
               RKR_STATUS_SUCCESS;
    }
    /// Skip `n` frames without parsing atoms.
    std::size_t skip(std::size_t n) {
        if (!iterator_ptr_)
            return 0;
        return con_frame_iterator_skip(iterator_ptr_.get(), n);
    }
    /// Skip `index` frames, then take the next parsed frame.
    std::optional<ConFrame> nth(std::size_t index);

    /**
     * @brief Returns an iterator to the beginning of the sequence of frames.
     */
    Iterator begin();
    /**
     * @brief Returns an iterator to the end of the sequence.
     */
    Iterator end();

  private:
    // Custom deleter for the CConFrameIterator to call the C free function.
    struct IteratorDeleter {
        void operator()(CConFrameIterator *ptr) const {
            if (ptr) {
                free_con_frame_iterator(ptr);
            }
        }
    };

    std::unique_ptr<CConFrameIterator, IteratorDeleter> iterator_ptr_;
};

/**
 * @brief A C++ wrapper for a simulation frame handle.
 *
 * This class follows RAII to manage the memory of an opaque `RKRConFrame`
 * handle. It provides accessor methods to safely retrieve data from the
 * underlying Rust object.
 */
class ConFrame {
  public:
    friend class ConFrameIterator;
    friend class ConFrameIterator::Iterator;
    friend class ConFrameWriter;
    friend class ConFrameBuilder;
    friend ConFrame read_first_frame(const std::filesystem::path &);
    friend ConFrame read_nth_frame(const std::filesystem::path &, std::size_t);
    friend class Trajectory;
    friend std::vector<ConFrame> read_all_frames(const std::filesystem::path &);
    friend ConFrame read_chemfiles_first(const std::filesystem::path &);
    friend ConFrame read_chemfiles_nth(const std::filesystem::path &,
                                      std::size_t);
    friend std::vector<ConFrame>
    adopt_frame_handles(RKRConFrame **, size_t, const std::filesystem::path &);

    ConFrame(const ConFrame &) = delete;
    ConFrame &operator=(const ConFrame &) = delete;
    ConFrame(ConFrame &&) = default;
    ConFrame &operator=(ConFrame &&) = default;

    const std::array<double, 3> &cell() const;
    const std::array<double, 3> &angles() const;
    const std::vector<Atom> &atoms() const;
    const std::array<std::string, 2> &prebox_header() const;
    const std::array<std::string, 2> &postbox_header() const;
    bool has_velocities() const;
    bool has_forces() const;
    /// True when at least one atom carries a per-atom energy
    /// contribution (file declared an `"energies"` section).
    bool has_energies() const;
    /// True when the frame declares a `"displacements"` section
    /// (per-atom 3-vector in Angstrom, e.g. a normal mode).
    bool has_displacements() const;
    /// True when the frame declares a `"spreads"` section
    /// (per-atom 3-vector in Angstrom, e.g. a normal mode).
    bool has_spreads() const;

    /// Returns the position of an atom in the frame whose `atom_id`
    /// equals the given id, or `std::nullopt` if no such atom exists.
    /// O(N) per call.
    std::optional<size_t> atom_index_by_id(uint64_t atom_id) const;

    /// `perm[i]` is the index in `other` of this frame's atom `i`.
    /// `strict` also requires the mass and the fixed mask to agree.
    std::vector<size_t> atom_id_permutation(const ConFrame &other,
                                            bool strict = true) const;

    /// `other` stored in this frame's atom order.
    ConFrame reorder_like(const ConFrame &other, bool strict = true) const;

    /// The atoms at `indices`, in that order, as a frame of their own.
    /// Each keeps its position, symbol, mass, fixed flags, id and its row
    /// of every per-atom section; the cell and the metadata are this
    /// frame's.
    ConFrame subframe(const std::vector<size_t> &indices) const;

    /// Minimum-image displacement of each atom toward the same id in
    /// `other`. The cell is this frame's. An open axis is not wrapped
    /// through the full 3D inverse.
    std::vector<std::array<double, 3>>
    minimum_image_displacements(const ConFrame &other, bool strict = true) const;

    uint32_t spec_version() const;
    std::string metadata_json() const;

    /// Per-frame total energy. Returns NaN if absent (legacy, prefer
    /// `energy_opt()`).
    double energy() const;
    /// Campaign finite energy (index_proj); NaN if missing or non-finite.
    double index_energy() const;
    /// Canonical multiset formula for campaign indexes (e.g. Cu:2|H:2).
    std::string composition_formula() const;
    double total_mass() const;
    double cell_volume() const;
    double fmax() const;
    /// bit0 forces, bit1 velocities, bit2 energies.
    uint8_t sections_mask() const;
    uint32_t index_natoms() const;
    /// Full campaign projection as JSON (same fields as readcon-db prepare).
    std::string index_projection_json() const;
    /// Zero-based frame index. Returns UINT64_MAX if absent (legacy,
    /// prefer `frame_index_opt()`).
    uint64_t frame_index() const;
    /// Simulation time. Returns NaN if absent (legacy, prefer
    /// `time_opt()`).
    double time() const;
    /// Integration timestep. Returns NaN if absent (legacy, prefer
    /// `timestep_opt()`).
    double timestep() const;
    /// NEB bead index. Returns UINT64_MAX if absent (legacy, prefer
    /// `neb_bead_opt()`).
    uint64_t neb_bead() const;
    /// NEB band index. Returns UINT64_MAX if absent (legacy, prefer
    /// `neb_band_opt()`).
    uint64_t neb_band() const;

    /// Per-frame total energy if present, else nullopt.
    std::optional<double> energy_opt() const;
    /// Zero-based frame index if present, else nullopt.
    std::optional<uint64_t> frame_index_opt() const;
    /// Simulation time if present, else nullopt.
    std::optional<double> time_opt() const;
    /// Integration timestep if present, else nullopt.
    std::optional<double> timestep_opt() const;
    /// NEB bead index if present, else nullopt.
    std::optional<uint64_t> neb_bead_opt() const;
    /// NEB band index if present, else nullopt.
    std::optional<uint64_t> neb_band_opt() const;
    /// Potential type string (e.g. "EMT") if present, else nullopt.
    std::optional<std::string> potential_type() const;

    /**
     * Optional frame topology from `metadata["bonds"]` (0-based atom_data indices).
     * Empty when absent. Enables chemfiles `bonds:` / `angles:` / `is_bonded`
     * selection when the library is built with chemfiles.
     */
    std::vector<Bond> bonds() const;

    /// True when `metadata["bonds"]` is present and non-empty.
    bool has_bonds() const;

    /**
     * Evaluate a chemfiles selection-language string on this frame.
     *
     * Requires a library built with chemfiles (`rkr_has_chemfiles_support()`).
     * Throws `std::runtime_error` on failure (invalid grammar, missing support).
     *
     * @param selection Chemfiles selection string, e.g. `"name O"` or `"all"`.
     */
    SelectionResult select(std::string_view selection) const;

    /**
     * Atom-context convenience: returns sorted unique primary indices for
     * selections such as `"name H"`. Throws if the selection is not atom context.
     */
    std::vector<size_t> select_atom_indices(std::string_view selection) const;


    /**
     * Atom count without materializing CFrame / AoS atoms cache.
     */
    std::size_t atom_count() const {
        return frame_handle_ ? static_cast<std::size_t>(rkr_frame_atom_count(frame_handle_.get()))
                             : 0;
    }

    /** Borrowed SoA view. `data` valid until this ConFrame is destroyed. */
    RKRArrayView xyz_view() const {
        RKRArrayView v{};
        if (!frame_handle_)
            return v;
        rkr_frame_xyz_view(frame_handle_.get(), &v);
        return v;
    }
    RKRArrayView velocities_view() const {
        RKRArrayView v{};
        if (frame_handle_)
            rkr_frame_velocities_view(frame_handle_.get(), &v);
        return v;
    }
    RKRArrayView forces_view() const {
        RKRArrayView v{};
        if (frame_handle_)
            rkr_frame_forces_view(frame_handle_.get(), &v);
        return v;
    }
    RKRArrayView displacements_view() const {
        RKRArrayView v{};
        if (frame_handle_)
            rkr_frame_displacements_view(frame_handle_.get(), &v);
        return v;
    }
    RKRArrayView spreads_view() const {
        RKRArrayView v{};
        if (frame_handle_)
            rkr_frame_spreads_view(frame_handle_.get(), &v);
        return v;
    }

    /**
     * Row-major f64 xyz, no copy. Null if storage is not float64.
     * `n` receives the atom count.
     */
    const double *xyz_f64(std::size_t *n) const {
        if (!frame_handle_) {
            if (n)
                *n = 0;
            return nullptr;
        }
        uintptr_t nn = 0;
        const double *p = rkr_frame_xyz_f64(frame_handle_.get(), &nn);
        if (n)
            *n = static_cast<std::size_t>(nn);
        return p;
    }
    const double *velocities_f64(std::size_t *n) const {
        if (!frame_handle_) {
            if (n)
                *n = 0;
            return nullptr;
        }
        uintptr_t nn = 0;
        const double *p = rkr_frame_velocities_f64(frame_handle_.get(), &nn);
        if (n)
            *n = static_cast<std::size_t>(nn);
        return p;
    }
    const double *forces_f64(std::size_t *n) const {
        if (!frame_handle_) {
            if (n)
                *n = 0;
            return nullptr;
        }
        uintptr_t nn = 0;
        const double *p = rkr_frame_forces_f64(frame_handle_.get(), &nn);
        if (n)
            *n = static_cast<std::size_t>(nn);
        return p;
    }
    const double *displacements_f64(std::size_t *n) const {
        if (!frame_handle_) {
            if (n)
                *n = 0;
            return nullptr;
        }
        uintptr_t nn = 0;
        const double *p = rkr_frame_displacements_f64(frame_handle_.get(), &nn);
        if (n)
            *n = static_cast<std::size_t>(nn);
        return p;
    }
    const double *spreads_f64(std::size_t *n) const {
        if (!frame_handle_) {
            if (n)
                *n = 0;
            return nullptr;
        }
        uintptr_t nn = 0;
        const double *p = rkr_frame_spreads_f64(frame_handle_.get(), &nn);
        if (n)
            *n = static_cast<std::size_t>(nn);
        return p;
    }

    /** Row-major xyz length >= 3*N. Status from C ABI. */
    RKRStatus copy_positions(double *out, std::size_t out_len) const {
        if (!frame_handle_)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_copy_positions(frame_handle_.get(), out, out_len);
    }
    RKRStatus copy_velocities(double *out, std::size_t out_len) const {
        if (!frame_handle_)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_copy_velocities(frame_handle_.get(), out, out_len);
    }
    RKRStatus copy_forces(double *out, std::size_t out_len) const {
        if (!frame_handle_)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_copy_forces(frame_handle_.get(), out, out_len);
    }
    RKRStatus copy_displacements(double *out, std::size_t out_len) const {
        if (!frame_handle_)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_copy_displacements(frame_handle_.get(), out, out_len);
    }
    RKRStatus copy_spreads(double *out, std::size_t out_len) const {
        if (!frame_handle_)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_copy_spreads(frame_handle_.get(), out, out_len);
    }
    RKRStatus copy_atom_energies(double *out, std::size_t out_len) const {
        if (!frame_handle_)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_copy_atom_energies(frame_handle_.get(), out, out_len);
    }
    RKRStatus copy_masses(double *out, std::size_t out_len) const {
        if (!frame_handle_)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_copy_masses(frame_handle_.get(), out, out_len);
    }
    RKRStatus copy_atom_ids(uint64_t *out, std::size_t out_len) const {
        if (!frame_handle_)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_copy_atom_ids(frame_handle_.get(), out, out_len);
    }
    /** DLPack positions (caller: rkr_dlpack_delete). Default float64/CPU. */
    RKRStatus positions_dlpack(RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_positions_dlpack(frame_handle_.get(), out_tensor);
    }
    /** Positions with DLPack dtype/device (`DLDataType` + `DLDevice`; CPU + f32/f64 for now). */
    RKRStatus positions_dlpack(const RKRDlpackExportOptions &opts,
                               RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_positions_dlpack_ex(frame_handle_.get(), &opts, out_tensor);
    }
    /** DLPack velocities; SECTION_ABSENT (-8) if the frame has none. */
    RKRStatus velocities_dlpack(RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_velocities_dlpack(frame_handle_.get(), out_tensor);
    }
    RKRStatus velocities_dlpack(const RKRDlpackExportOptions &opts,
                                RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_velocities_dlpack_ex(frame_handle_.get(), &opts, out_tensor);
    }
    /** DLPack forces; SECTION_ABSENT if missing. */
    RKRStatus forces_dlpack(RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_forces_dlpack(frame_handle_.get(), out_tensor);
    }
    RKRStatus forces_dlpack(const RKRDlpackExportOptions &opts,
                            RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_forces_dlpack_ex(frame_handle_.get(), &opts, out_tensor);
    }
    /** DLPack displacements; SECTION_ABSENT if missing. */
    RKRStatus displacements_dlpack(RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_displacements_dlpack(frame_handle_.get(), out_tensor);
    }
    RKRStatus displacements_dlpack(const RKRDlpackExportOptions &opts,
                                   RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_displacements_dlpack_ex(frame_handle_.get(), &opts, out_tensor);
    }
    /** DLPack spreads; SECTION_ABSENT if missing. */
    RKRStatus spreads_dlpack(RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_spreads_dlpack(frame_handle_.get(), out_tensor);
    }
    RKRStatus spreads_dlpack(const RKRDlpackExportOptions &opts,
                                   RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_spreads_dlpack_ex(frame_handle_.get(), &opts, out_tensor);
    }
    /** DLPack per-atom energies; SECTION_ABSENT if missing. */
    RKRStatus atom_energies_dlpack(RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_atom_energies_dlpack(frame_handle_.get(), out_tensor);
    }
    RKRStatus atom_energies_dlpack(const RKRDlpackExportOptions &opts,
                                   RKRDLManagedTensorVersioned **out_tensor) const {
        if (!frame_handle_ || !out_tensor)
            return RKR_STATUS_NULL_POINTER;
        return rkr_frame_atom_energies_dlpack_ex(frame_handle_.get(), &opts, out_tensor);
    }

    const RKRConFrame *get_handle() const { return frame_handle_.get(); }

  private:
    struct FrameDeleter {
        void operator()(RKRConFrame *ptr) const {
            if (ptr)
                free_rkr_frame(ptr);
        }
    };
    explicit ConFrame(RKRConFrame *frame_handle);
    std::unique_ptr<RKRConFrame, FrameDeleter> frame_handle_;

    // --- Caching Implementation ---
    void cache_data() const;
    mutable bool is_cached_ = false;
    mutable std::vector<Atom> atoms_cache_;
    mutable std::array<double, 3> cell_cache_{};
    mutable std::array<double, 3> angles_cache_{};
    mutable std::array<std::string, 2> prebox_header_cache_;
    mutable std::array<std::string, 2> postbox_header_cache_;
    mutable bool has_velocities_cache_ = false;
    mutable bool has_forces_cache_ = false;
    mutable bool has_energies_cache_ = false;
};

/**
 * @brief One chemfiles selection match (1-4 atom indices).
 */
struct SelectionMatch {
    uint32_t size = 0;
    std::array<uint64_t, 4> atoms{{UINT64_MAX, UINT64_MAX, UINT64_MAX, UINT64_MAX}};
};

/**
 * @brief RAII result of `ConFrame::select` / `rkr_frame_select`.
 *
 * Only meaningful when the linked `readcon_core` was built with chemfiles.
 */
class SelectionResult {
  public:
    SelectionResult() = default;
    SelectionResult(const SelectionResult &) = delete;
    SelectionResult &operator=(const SelectionResult &) = delete;
    SelectionResult(SelectionResult &&) = default;
    SelectionResult &operator=(SelectionResult &&) = default;

    explicit SelectionResult(RKRSelectionResult *handle) : handle_(handle) {}

    uint64_t match_count() const {
        return handle_ ? rkr_selection_result_match_count(handle_.get()) : 0;
    }

    uint32_t context_size() const {
        return handle_ ? rkr_selection_result_context_size(handle_.get()) : 0;
    }

    SelectionMatch match_at(uint64_t index) const {
        SelectionMatch m;
        if (!handle_) {
            throw std::runtime_error("SelectionResult: null handle");
        }
        uint32_t size = 0;
        RKRStatus st = rkr_selection_result_match_at(handle_.get(), index, m.atoms.data(), &size);
        if (st != RKR_STATUS_SUCCESS) {
            throw std::runtime_error(std::string("rkr_selection_result_match_at: ") +
                                     rkr_status_message(st));
        }
        m.size = size;
        return m;
    }

    /// Primary atom index per match (length == match_count()).
    std::vector<uint64_t> primary_indices() const {
        if (!handle_) {
            return {};
        }
        const uint64_t n = match_count();
        std::vector<uint64_t> out(static_cast<size_t>(n));
        if (n == 0) {
            return out;
        }
        uint64_t written = 0;
        RKRStatus st =
            rkr_selection_result_primary_indices(handle_.get(), out.data(), n, &written);
        if (st != RKR_STATUS_SUCCESS) {
            throw std::runtime_error(std::string("rkr_selection_result_primary_indices: ") +
                                     rkr_status_message(st));
        }
        out.resize(static_cast<size_t>(written));
        return out;
    }

    const RKRSelectionResult *get_handle() const { return handle_.get(); }

  private:
    struct Deleter {
        void operator()(RKRSelectionResult *p) const {
            if (p)
                rkr_selection_result_free(p);
        }
    };
    std::unique_ptr<RKRSelectionResult, Deleter> handle_;
};

inline bool has_chemfiles_support() { return rkr_has_chemfiles_support() != 0; }

inline std::vector<size_t> ConFrame::select_atom_indices(std::string_view selection) const {
    SelectionResult res = select(selection);
    if (res.context_size() != 1) {
        throw std::runtime_error("select_atom_indices requires an atom-context selection");
    }
    auto prim = res.primary_indices();
    std::vector<size_t> out;
    out.reserve(prim.size());
    for (auto i : prim) {
        out.push_back(static_cast<size_t>(i));
    }
    std::sort(out.begin(), out.end());
    out.erase(std::unique(out.begin(), out.end()), out.end());
    return out;
}

/**
 * @brief A C++ wrapper for writing frames to a .con file.
 *
 * This class follows RAII to manage the underlying file handle from the Rust
 * library. It opens the file on construction and automatically closes it on
 * destruction.
 */
class ConFrameWriter {
  public:
    /**
     * @brief Compression codec applied to the output stream.
     *
     * The Rust core transparently reads gzip and (with the `zstd` Cargo
     * feature) zstd streams; these codecs expose the matching writers.
     * `Zstd` requires readcon-core to have been built with the `zstd`
     * feature: the backing C symbols are only declared when
     * `READCON_CORE_HAS_ZSTD` is defined, and requesting `Zstd` without
     * that support throws std::runtime_error.
     */
    enum class Compression { None, Gzip, Zstd };

    /**
     * @brief Whether a path writer replaces the file or extends it.
     *
     * `Append` is only valid for an uncompressed file. A missing file is
     * created. A non-empty file that does not end in a newline receives
     * one before the next frame.
     */
    enum class OpenMode { Truncate, Append };

    /**
     * @brief Constructs a writer and opens the specified file for writing.
     * @param path The path to the output .con file.
     * @throws std::runtime_error if the file cannot be created.
     *
     * The default numeric text is binary64 round-trip. Pass `precision`
     * for a fixed number of digits after the decimal.
     */
    explicit ConFrameWriter(const std::filesystem::path &path);
    explicit ConFrameWriter(const std::filesystem::path &path, uint8_t precision);

    /**
     * @brief Constructs a writer that compresses the output stream.
     * @param path The path to the output .con file.
     * @param compression Compression codec for the output stream.
     * @param precision Digits after the decimal. Omit it for round-trip text.
     * @throws std::runtime_error if the writer cannot be created, including
     *         when `Compression::Zstd` is requested but the library was built
     *         without the `zstd` feature (`READCON_CORE_HAS_ZSTD` undefined).
     */
    explicit ConFrameWriter(const std::filesystem::path &path,
                            Compression compression);
    explicit ConFrameWriter(const std::filesystem::path &path,
                            Compression compression, uint8_t precision);

    /**
     * @brief Opens `path` for a truncating write or an uncompressed append.
     * @throws std::runtime_error if the file cannot be opened, or if
     *         `OpenMode::Append` is asked to extend a gzip or zstd path.
     */
    explicit ConFrameWriter(const std::filesystem::path &path, OpenMode mode);
    explicit ConFrameWriter(const std::filesystem::path &path, OpenMode mode,
                            uint8_t precision);

    /**
     * @brief Opens a writer through create_writer_from_path_round_trip_c.
     *
     * Finite binary64 values round-trip. The default path constructor
     * uses the same text. Call this when the round-trip entry point
     * must be named.
     * @throws readcon::Error if the file cannot be created.
     */
    static ConFrameWriter round_trip(const std::filesystem::path &path);

    /**
     * @brief Picks a compression codec from a path's file extension.
     * @param path The output path to inspect.
     * @return `Compression::Gzip` for `.gz`, `Compression::Zstd` for `.zst`,
     *         `Compression::None` otherwise.
     *
     * Mirrors the Rust `detect_compression_from_extension` helper so a
     * single call site can route `.con`, `.con.gz`, and `.con.zst` paths
     * to the matching writer.
     */
    static Compression compression_from_extension(
        const std::filesystem::path &path);

    /**
     * @brief Writes all frames from a vector to the file.
     * @param frames A vector of ConFrame objects.
     * @throws std::runtime_error if the write operation fails.
     */
    void extend(const std::vector<ConFrame> &frames);

    /**
     * @brief Flushes buffered frames to the file.
     *
     * After this returns, a reader sees a complete, parseable prefix,
     * before this object is destroyed.
     * @throws std::runtime_error if the flush fails.
     */
    void flush();

    /// Campaign-stable CON serialization (deterministic metadata key order).
    void set_canonical(bool on);
    [[nodiscard]] bool is_canonical() const {
        return rkr_writer_is_canonical(writer_handle_.get()) != 0;
    }

  private:
    explicit ConFrameWriter(const std::filesystem::path &path, OpenMode mode,
                            std::optional<uint8_t> precision);

    struct WriterDeleter {
        void operator()(RKRConFrameWriter *ptr) const {
            if (ptr)
                free_rkr_writer(ptr);
        }
    };
    explicit ConFrameWriter(RKRConFrameWriter *raw);

    std::unique_ptr<RKRConFrameWriter, WriterDeleter> writer_handle_;
};

/**
 * @brief Serializes frames to CON text. No file is created.
 *
 * The bytes match `ConFrameWriter` writing the same frames to a new file.
 * @throws std::runtime_error if a frame cannot be serialized.
 */
[[nodiscard]] std::string
write_frames_to_string(const std::vector<ConFrame> &frames);

/**
 * @brief A builder for constructing ConFrame objects from in-memory data.
 *
 * Atoms are grouped by symbol in first-encounter order on build().
 * Recover insertion order from atom_id. build() throws if two atoms
 * share a symbol but disagree on mass.
 *
 * Example:
 *
 * readcon::ConFrameBuilder builder({10.0, 10.0, 10.0}, {90.0, 90.0, 90.0});
 * builder.add_atom("Cu", 0.0, 0.0, 0.0, true, 0, 63.546);
 * auto frame = builder.build();
 */
class ConFrameBuilder {
  public:
    /**
     * @brief Constructs a builder with cell dimensions, angles, and optional headers.
     *
     * @throws Error when a cell length or an angle is NaN or infinite. The
     * message reads like "NonFiniteValue: non-finite value: cell field
     * cell[1] is NaN" and the status is RKR_STATUS_PARSE_ERROR.
     */
    ConFrameBuilder(const std::array<double, 3> &cell,
                    const std::array<double, 3> &angles,
                    const std::array<std::string, 2> &prebox = {"", ""},
                    const std::array<std::string, 2> &postbox = {"", ""});

    ~ConFrameBuilder();
    ConFrameBuilder(const ConFrameBuilder &) = delete;
    ConFrameBuilder &operator=(const ConFrameBuilder &) = delete;
    ConFrameBuilder(ConFrameBuilder &&other) noexcept;
    ConFrameBuilder &operator=(ConFrameBuilder &&other) noexcept;

    /**
     * @brief Cheap copy-on-write clone of this builder.
     *
     * Per-atom buffers (positions, velocities, forces, masses, atom_ids,
     * energies) share storage with the source via ArcArray; the resulting
     * builder is a distinct mutable handle but pays only an Arc bump
     * up-front. Subsequent mutations on either builder trigger a
     * per-buffer copy-on-write so writes do not leak across clones.
     *
     * Intended for NEB-style consumers that need N+2 builders carrying
     * the same template data without paying N (N, 3) f64 copies.
     */
    [[nodiscard]] ConFrameBuilder clone() const;

    /**
     * @brief Parses and sets JSON metadata for the generated header line 2.
     *
     * The JSON must be an object. `con_spec_version` and `sections` are
     * managed automatically by the writer and ignored if present.
     */
    ConFrameBuilder &set_metadata_json(const std::string &metadata_json);

    /**
     * @brief Sets the units object from a JSON object.
     *
     * Example:
     * `{"length":"angstrom","energy":"eV","mass":"amu","time":"(amu*angstrom^2/eV)^0.5"}`.
     * Aliases are rewritten. The natural time spelling is kept byte for byte.
     * @throws readcon::Error when the JSON or a unit expression is invalid.
     */
    ConFrameBuilder &set_units(const std::string &units_json);

    /**
     * @brief Sets con_spec_minor before build.
     *
     * A v3 frame built without this call carries minor 1.
     * The writer does not invent or replace the minor.
     */
    ConFrameBuilder &set_con_spec_minor(uint32_t minor);

    /**
     * @brief Sets the major version that the built frame writes on line 2.
     *
     * 0, the default, writes the current major. 3 writes a CON 3 frame.
     * set_units() checks the units against this version, so call this
     * first. build() throws when the version is above the current major.
     */
    ConFrameBuilder &set_spec_version(uint32_t version);

    /// Sets a numeric metadata key.
    ConFrameBuilder &set_scalar_metadata(const std::string &key, double value);
    /// Sets a string metadata key.
    ConFrameBuilder &set_string_metadata(const std::string &key,
                                         const std::string &value);
    /// Sets the per-frame total energy metadata.
    ConFrameBuilder &set_energy(double energy);
    /// Sets the zero-based frame index metadata.
    ConFrameBuilder &set_frame_index(uint64_t idx);
    /// Sets the simulation time metadata.
    ConFrameBuilder &set_time(double time);
    /// Sets the timestep metadata.
    ConFrameBuilder &set_timestep(double dt);
    /// Sets the NEB bead index metadata.
    ConFrameBuilder &set_neb_bead(uint64_t bead);
    /// Sets the NEB band index metadata.
    ConFrameBuilder &set_neb_band(uint64_t band);

    /**
     * @brief Adds an atom and returns *this for chaining.
     *
     * Optional `velocity` and `force` parameters carry the per-atom
     * vector data. Pass `std::nullopt` (or rely on the default) for atoms
     * without that section.
     *
     * Example:
     * @code
     *   builder.add_atom("Cu", 0, 0, 0, {true, true, true}, 0, 63.546,
     *                    {{0.1, 0.2, 0.3}});
     * @endcode
     *
     * For chained per-atom attachment use the legacy `with_velocity` /
     * `with_force` helpers, which mutate the most recently added atom.
     */
    ConFrameBuilder &add_atom(
        const std::string &symbol, double x, double y, double z,
        const std::array<bool, 3> &fixed, uint64_t atom_id, double mass,
        std::optional<std::array<double, 3>> velocity = std::nullopt,
        std::optional<std::array<double, 3>> force = std::nullopt);

    /// Convenience overload for the all-axes-fixed boolean shorthand.
    ConFrameBuilder &add_atom(
        const std::string &symbol, double x, double y, double z, bool is_fixed,
        uint64_t atom_id, double mass,
        std::optional<std::array<double, 3>> velocity = std::nullopt,
        std::optional<std::array<double, 3>> force = std::nullopt);

    /// Attaches velocity to the most recently added atom (chainable).
    ConFrameBuilder &with_velocity(const std::array<double, 3> &v);
    /// Attaches force to the most recently added atom (chainable).
    ConFrameBuilder &with_force(const std::array<double, 3> &f);
    /// Attaches a displacement (Angstrom) to the most recently added atom
    /// (chainable). The frame auto-declares a `"displacements"` section
    /// on `build()` if any atom carries one.
    ConFrameBuilder &with_displacement(const std::array<double, 3> &d);
    /// Attaches a spread (Angstrom) to the most recently added atom
    /// (chainable). The frame auto-declares a `"spreads"` section
    /// on `build()` if any atom carries one.
    ConFrameBuilder &with_spread(const std::array<double, 3> &d);
    /// Attaches a per-atom energy contribution to the most recently
    /// added atom (chainable). The frame auto-declares an `"energies"`
    /// section on `build()` if any atom carries an energy.
    ConFrameBuilder &with_energy(double energy);

    // --- v0.11.0 in-place mutation API --------------------------------------
    //
    // Allows long-lived consumers to bulk-load atoms once and then update
    // positions / velocities / forces / energies in place across many
    // simulation steps, calling build() only at I/O boundaries.
    // Out-of-range index errors raise std::runtime_error via throw_on_error.

    /// Number of atoms currently held in the builder.
    [[nodiscard]] size_t atom_count() const;

    /// Updates the Cartesian position of an existing atom. Throws on
    /// out-of-range index.
    ConFrameBuilder &set_atom_position(size_t i, double x, double y, double z);
    /// Sets the velocity of an existing atom (auto-declares "velocities"
    /// section on build() if any atom carries a velocity).
    ConFrameBuilder &set_atom_velocity(size_t i,
                                       const std::array<double, 3> &v);
    /// Sets the force on an existing atom.
    ConFrameBuilder &set_atom_force(size_t i, const std::array<double, 3> &f);
    /// Sets the displacement (Angstrom) of an existing atom.
    ConFrameBuilder &set_atom_displacement(size_t i,
                                           const std::array<double, 3> &d);
    /// Sets the spread (Angstrom) of an existing atom.
    ConFrameBuilder &set_atom_spread(size_t i,
                                           const std::array<double, 3> &d);
    /// Sets the per-atom energy contribution of an existing atom.
    ConFrameBuilder &set_atom_energy(size_t i, double energy);
    /// Updates per-direction fixed flags `[fixed_x, fixed_y, fixed_z]`.
    ConFrameBuilder &set_atom_fixed(size_t i, const std::array<bool, 3> &fixed);
    /// Updates the mass of an existing atom.
    ConFrameBuilder &set_atom_mass(size_t i, double mass);
    /// Updates the atom_id (.con column 5 pre-grouping index) of an
    /// existing atom. The atom_ids buffer's data pointer stays stable
    /// across this call.
    ConFrameBuilder &set_atom_id(size_t i, uint64_t atom_id);

    /// Removes velocity / force / energy data from an existing atom.
    ConFrameBuilder &clear_atom_velocity(size_t i);
    ConFrameBuilder &clear_atom_force(size_t i);
    ConFrameBuilder &clear_atom_displacement(size_t i);
    ConFrameBuilder &clear_atom_spread(size_t i);
    ConFrameBuilder &clear_atom_energy(size_t i);

    /// Bulk-update positions for every atom from a flat row-major buffer
    /// `[x0,y0,z0,x1,y1,z1,...]` of length `3 * atom_count()`.
    ConFrameBuilder &set_positions_from_flat(const std::vector<double> &positions);
    /// Bulk-update forces from a flat row-major buffer of length `3 * atom_count()`.
    ConFrameBuilder &set_forces_from_flat(const std::vector<double> &forces);
    /// Bulk-update displacements (Angstrom) from a flat row-major buffer
    /// of length `3 * atom_count()`.
    ConFrameBuilder &
    set_displacements_from_flat(const std::vector<double> &displacements);
    /// Bulk-update spreads (Angstrom) from a flat row-major buffer
    /// of length `3 * atom_count()`.
    ConFrameBuilder &
    set_spreads_from_flat(const std::vector<double> &spreads);
    /// Bulk-update per-atom energies from a buffer of length `atom_count()`.
    ConFrameBuilder &set_atom_energies_from_flat(const std::vector<double> &energies);

    /// Read-only accessor: position of atom `i` as `(x, y, z)`.
    [[nodiscard]] std::array<double, 3> get_atom_position(size_t i) const;
    /// Read-only accessor: velocity of atom `i`, if any.
    [[nodiscard]] std::optional<std::array<double, 3>>
    get_atom_velocity(size_t i) const;
    /// Read-only accessor: force on atom `i`, if any.
    [[nodiscard]] std::optional<std::array<double, 3>>
    get_atom_force(size_t i) const;
    /// Read-only accessor: displacement of atom `i`, if any.
    [[nodiscard]] std::optional<std::array<double, 3>>
    get_atom_displacement(size_t i) const;
    /// Read-only accessor: spread of atom `i`, if any.
    [[nodiscard]] std::optional<std::array<double, 3>>
    get_atom_spread(size_t i) const;
    /// Read-only accessor: per-atom energy of atom `i`, if any.
    [[nodiscard]] std::optional<double> get_atom_energy(size_t i) const;
    /// Read-only accessor: mass of atom `i`.
    [[nodiscard]] double get_atom_mass(size_t i) const;

    /**
     * @name In-process zero-copy data accessors (v0.11.1)
     *
     * Raw pointer borrow into the builder's ndarray storage. The
     * intended use is `Eigen::Map<Eigen::Matrix<double, Eigen::Dynamic,
     * 3, Eigen::RowMajor>>(builder.positions_data(), N, 3)` and
     * equivalents in C, Fortran, and other in-process consumers. The
     * returned pointer is non-owning; the builder MUST outlive any
     * use, and the pointer becomes invalid if `add_atom` reallocates
     * the underlying buffer. Cross-language tensor consumers (NumPy,
     * PyTorch, Julia) should use the DLPack tier-3 accessors below
     * which carry shape / dtype / device metadata and respect the
     * DLPack ABI's deleter contract.
     *
     * @return raw pointer to the field's first element; nullptr if
     *         the section is absent or the builder is invalid.
     * @{
     */
    [[nodiscard]] double *positions_data() noexcept;
    [[nodiscard]] double *velocities_data() noexcept;
    [[nodiscard]] double *forces_data() noexcept;
    [[nodiscard]] double *displacements_data() noexcept;
    [[nodiscard]] double *spreads_data() noexcept;
    [[nodiscard]] double *atom_energies_data() noexcept;
    [[nodiscard]] double *masses_data() noexcept;
    [[nodiscard]] const uint64_t *atom_ids_data() const noexcept;
    /// @}

    /**
     * @brief Consumes the builder and returns a finalized ConFrame.
     *
     * The builder is invalidated after this call: every subsequent
     * method (add_atom, set_*, with_*, build) is a no-op or throws.
     * Construct a new ConFrameBuilder if you need to author another
     * frame.
     *
     * @throws std::runtime_error if the build fails or if `build()`
     *         is called on an already-consumed builder.
     */
    ConFrame build();

  private:
    RKRConFrameBuilder *builder_handle_ = nullptr;
};

// --- Convenience free functions ---

inline std::string status_message(RKRStatus status) {
    const char *message = rkr_status_message(status);
    return message ? std::string(message) : std::string("unknown status");
}

/**
 * @brief Returns the atomic number for a chemical symbol, or 0 if the
 *        symbol is unknown. Coverage is H..U (Z = 1..=92);
 *        case-sensitive.
 */
inline uint64_t symbol_to_z(const std::string &symbol) {
    return rkr_symbol_to_z(symbol.c_str());
}

/**
 * @brief Returns the chemical symbol for an atomic number, or "X" for
 *        unknown values. The returned string is process-static; copying
 *        into a std::string is safe.
 */
inline std::string z_to_symbol(uint64_t z) {
    const char *symbol = rkr_z_to_symbol(z);
    return symbol ? std::string(symbol) : std::string("X");
}

class Error : public std::runtime_error {
  public:
    int32_t code;
    uint32_t line;
    uint64_t frame_index;

    Error(int32_t code_, std::string message, uint32_t line_, uint64_t frame_index_)
        : std::runtime_error(std::move(message)), code(code_), line(line_),
          frame_index(frame_index_) {}

    static Error from_last(const std::string &operation) {
        const rkr_error *err = rkr_last_error();
        if (err != nullptr && err->message != nullptr) {
            return Error(err->code, operation + ": " + err->message, err->line,
                         err->frame_index);
        }
        if (err != nullptr) {
            return Error(err->code, operation, err->line, err->frame_index);
        }
        return Error(static_cast<int32_t>(RKR_STATUS_INTERNAL_ERROR), operation, 0, 0);
    }
};

inline void throw_on_error(RKRStatus status, const std::string &operation) {
    if (status != RKRStatus::RKR_STATUS_SUCCESS) {
        throw Error::from_last(operation);
    }
}

inline SelectionResult ConFrame::select(std::string_view selection) const {
    if (!has_chemfiles_support()) {
        throw std::runtime_error(
            "readcon::ConFrame::select requires a chemfiles-enabled readcon_core build");
    }
    std::string sel(selection);
    RKRSelectionResult *raw = nullptr;
    RKRStatus st = rkr_frame_select(frame_handle_.get(), sel.c_str(), &raw);
    if (st != RKR_STATUS_SUCCESS) {
        throw Error::from_last("rkr_frame_select");
    }
    return SelectionResult(raw);
}

/**
 * @brief Reads the first frame from a .con file using mmap.
 * @throws std::runtime_error on failure.
 */
inline ConFrame read_first_frame(const std::filesystem::path &path) {
    RKRConFrame *handle = rkr_read_first_frame(path.string().c_str());
    if (!handle) {
        throw Error::from_last("Failed to read first frame from: " + path.string());
    }
    return ConFrame(handle);
}

inline std::size_t count_frames(const std::filesystem::path &path) {
    std::size_t n = rkr_count_frames(path.string().c_str());
    if (n == static_cast<std::size_t>(-1))
        throw Error::from_last("count_frames failed: " + path.string());
    return n;
}

inline ConFrame read_nth_frame(const std::filesystem::path &path,
                               std::size_t index) {
    RKRConFrame *handle = rkr_read_nth_frame(path.string().c_str(), index);
    if (!handle) {
        throw Error::from_last("Failed to read frame " + std::to_string(index) +
                               " from: " + path.string());
    }
    return ConFrame(handle);
}

/**
 * @brief Random access to the frames of one file (`rkr_trajectory_*`).
 *
 * The file is read once and its frame index is kept. An uncompressed file
 * reuses a valid `<path>.rcidx`; `write_index` writes a fresh scan there.
 */
class Trajectory {
  public:
    explicit Trajectory(const std::filesystem::path &path,
                        bool write_index = true)
        : handle_(rkr_trajectory_open(path.string().c_str(),
                                      write_index ? 1 : 0)) {
        if (!handle_) {
            const char *msg = rkr_last_error_message();
            throw std::runtime_error("Failed to open " + path.string() +
                                     (msg ? std::string(": ") + msg : ""));
        }
    }

    std::size_t size() const { return rkr_trajectory_len(handle_.get()); }

    /// @throws std::out_of_range past the end, std::runtime_error when the
    /// frame does not parse.
    ConFrame at(std::size_t index) const {
        RKRConFrame *frame = nullptr;
        RKRStatus st = rkr_trajectory_read_frame(handle_.get(), index, &frame);
        if (st == RKRStatus::RKR_STATUS_SUCCESS)
            return ConFrame(frame);
        const char *msg = rkr_last_error_message();
        std::string what = msg ? msg : rkr_status_message(st);
        if (st == RKRStatus::RKR_STATUS_INDEX_OUT_OF_BOUNDS)
            throw std::out_of_range(what);
        throw std::runtime_error(what);
    }

    ConFrame operator[](std::size_t index) const { return at(index); }

  private:
    struct Deleter {
        void operator()(RKRTrajectory *ptr) const { rkr_trajectory_free(ptr); }
    };
    std::unique_ptr<RKRTrajectory, Deleter> handle_;
};

inline ConFrame read_chemfiles_first(const std::filesystem::path &path) {
    RKRConFrame *handle = rkr_read_chemfiles_first(path.string().c_str());
    if (!handle) {
        throw Error::from_last("Failed to read chemfiles first frame from: " +
                               path.string());
    }
    return ConFrame(handle);
}

inline ConFrame read_chemfiles_nth(const std::filesystem::path &path,
                                   std::size_t index) {
    RKRConFrame *handle = rkr_read_chemfiles_nth(path.string().c_str(), index);
    if (!handle) {
        throw Error::from_last("Failed to read chemfiles frame " +
                               std::to_string(index) + " from: " + path.string());
    }
    return ConFrame(handle);
}

inline std::size_t chemfiles_nsteps(const std::filesystem::path &path) {
    std::size_t n = rkr_chemfiles_nsteps(path.string().c_str());
    if (n == static_cast<std::size_t>(-1)) {
        throw Error::from_last("chemfiles_nsteps failed: " + path.string());
    }
    return n;
}

/**
 * @brief Reads all frames from a .con file using mmap.
 * @throws std::runtime_error on failure.
 */
inline std::vector<ConFrame>
adopt_frame_handles(RKRConFrame **handles, size_t num_frames,
                    const std::filesystem::path &path) {
    if (!handles) {
        throw Error::from_last("Failed to read frames from: " + path.string());
    }
    std::vector<ConFrame> frames;
    frames.reserve(num_frames);
    for (size_t i = 0; i < num_frames; ++i) {
        frames.emplace_back(ConFrame(handles[i]));
    }
    // Null out the handles since they're now owned by ConFrame objects,
    // then free the array via the Rust allocator.
    for (size_t i = 0; i < num_frames; ++i) {
        handles[i] = nullptr;
    }
    free_rkr_frame_array(handles, num_frames);
    return frames;
}

inline std::vector<ConFrame> read_all_frames(const std::filesystem::path &path) {
    size_t num_frames = 0;
    RKRConFrame **handles = rkr_read_all_frames(path.string().c_str(), &num_frames);
    return adopt_frame_handles(handles, num_frames, path);
}

inline std::vector<ConFrame> read_chemfiles(const std::filesystem::path &path) {
    size_t num_frames = 0;
    RKRConFrame **handles = rkr_read_chemfiles(path.string().c_str(), &num_frames);
    return adopt_frame_handles(handles, num_frames, path);
}

/// Read every chemfiles step with an explicit worker count.
///
/// `n_threads == 0` uses the machine count, capped at 8. `n_threads == 1`
/// scans a frame of at least 65536 atoms on one worker. A larger count is
/// capped at 64.
inline std::vector<ConFrame>
read_chemfiles(const std::filesystem::path &path, std::size_t n_threads) {
    size_t num_frames = 0;
    RKRConFrame **handles = rkr_read_chemfiles_n_threads(
        path.string().c_str(), &num_frames, n_threads);
    return adopt_frame_handles(handles, num_frames, path);
}

inline std::vector<ConFrame>
read_chemfiles_range(const std::filesystem::path &path, std::size_t start,
                     std::size_t step, std::size_t stop,
                     const std::filesystem::path *topology = nullptr,
                     bool guess_bonds = false) {
    size_t num_frames = 0;
    std::string topo_owned;
    const char *topo = nullptr;
    if (topology) {
        topo_owned = topology->string();
        topo = topo_owned.c_str();
    }
    std::string path_owned = path.string();
    RKRConFrame **handles =
        rkr_read_chemfiles_range(path_owned.c_str(), start, step, stop, topo,
                                 guess_bonds ? 1 : 0, &num_frames);
    return adopt_frame_handles(handles, num_frames, path);
}

/// Read all frames with an explicit worker count.
///
/// `n_threads == 0` is the automatic policy. `n_threads == 1` is
/// sequential. `n_threads >= 2` pins a Rayon pool when the library is
/// built with `parallel`.
inline std::vector<ConFrame>
read_all_frames(const std::filesystem::path &path, std::size_t n_threads) {
    size_t num_frames = 0;
    RKRConFrame **handles = rkr_read_all_frames_n_threads(
        path.string().c_str(), &num_frames, n_threads);
    return adopt_frame_handles(handles, num_frames, path);
}

/// Coordinates of every frame, no per-atom frame objects.
///
/// `data()` is row-major `x y z` and stays valid until this object is
/// destroyed. `n_threads` below 2 parses on the calling thread.
class PositionBlock {
  public:
    PositionBlock() noexcept = default;
    PositionBlock(const PositionBlock &) = delete;
    PositionBlock &operator=(const PositionBlock &) = delete;
    PositionBlock(PositionBlock &&other) noexcept { move_from(other); }
    PositionBlock &operator=(PositionBlock &&other) noexcept {
        if (this != &other) {
            reset();
            move_from(other);
        }
        return *this;
    }
    ~PositionBlock() { reset(); }

    std::size_t n_frames() const noexcept { return n_frames_; }
    std::size_t n_atoms() const noexcept { return n_atoms_; }
    const double *data() const noexcept { return values_; }
    std::size_t size() const noexcept { return n_frames_ * n_atoms_ * 3; }

  private:
    friend PositionBlock read_positions(const char *, std::size_t);
    void reset() noexcept {
        if (block_ != nullptr) {
            rkr_free_position_block(block_);
            block_ = nullptr;
            values_ = nullptr;
        }
    }
    void move_from(PositionBlock &other) noexcept {
        block_ = other.block_;
        values_ = other.values_;
        n_frames_ = other.n_frames_;
        n_atoms_ = other.n_atoms_;
        other.block_ = nullptr;
        other.values_ = nullptr;
        other.n_frames_ = 0;
        other.n_atoms_ = 0;
    }

    RKRPositionBlock *block_ = nullptr;
    const double *values_ = nullptr;
    std::size_t n_frames_ = 0;
    std::size_t n_atoms_ = 0;
};

inline PositionBlock read_positions(const char *filename, std::size_t n_threads) {
    uintptr_t n_frames = 0;
    uintptr_t n_atoms = 0;
    RKRPositionBlock *raw = rkr_read_positions_n_threads(
        filename, &n_frames, &n_atoms, n_threads);
    if (raw == nullptr) {
        throw Error::from_last(std::string("read_positions failed: ") +
                               (filename != nullptr ? filename : ""));
    }
    PositionBlock block;
    block.block_ = raw;
    block.values_ = rkr_position_block_values(raw);
    block.n_frames_ = n_frames;
    block.n_atoms_ = n_atoms;
    return block;
}

inline PositionBlock read_positions(const std::filesystem::path &path,
                                    std::size_t n_threads = 1) {
    // `c_str()` is the stored path. `path.string()` would copy it on
    // every call, which showed up on a million-atom read.
    return read_positions(path.c_str(), n_threads);
}

// --- Implementation of ConFrameIterator and its nested Iterator ---

inline ConFrameIterator::ConFrameIterator(const std::filesystem::path &path) {
    CConFrameIterator *iter_ptr = read_con_file_iterator(path.string().c_str());
    if (!iter_ptr) {
        throw Error::from_last("Failed to open .con file for iteration: " +
                               path.string());
    }
    iterator_ptr_.reset(iter_ptr);
}

inline std::optional<ConFrame> ConFrameIterator::nth(std::size_t index) {
    if (!iterator_ptr_)
        return std::nullopt;
    RKRConFrame *h = con_frame_iterator_nth(iterator_ptr_.get(), index);
    if (!h)
        return std::nullopt;
    return ConFrame(h);
}

inline ConFrameIterator::Iterator ConFrameIterator::begin() {
    return Iterator(iterator_ptr_.get());
}
inline ConFrameIterator::Iterator ConFrameIterator::end() {
    return Iterator(nullptr);
}
inline bool
ConFrameIterator::Iterator::operator==(const Iterator &other) const {
    return current_frame_ == other.current_frame_;
}
inline bool
ConFrameIterator::Iterator::operator!=(const Iterator &other) const {
    return !(*this == other);
}
inline ConFrameIterator::Iterator::Iterator(CConFrameIterator *iterator_ptr)
    : iterator_ptr_(iterator_ptr) {
    if (iterator_ptr_)
        fetch_next_frame();
}

inline void ConFrameIterator::Iterator::fetch_next_frame() {
    RKRConFrame *frame_handle = con_frame_iterator_next(iterator_ptr_);
    if (frame_handle) {
        current_frame_ = std::unique_ptr<ConFrame>(new ConFrame(frame_handle));
    } else {
        current_frame_ = nullptr;
    }
}

inline ConFrame &ConFrameIterator::Iterator::operator*() {
    return *current_frame_;
}
inline ConFrame *ConFrameIterator::Iterator::operator->() {
    return current_frame_.get();
}
inline ConFrameIterator::Iterator &ConFrameIterator::Iterator::operator++() {
    fetch_next_frame();
    return *this;
}

// --- Implementation of ConFrame methods ---

inline ConFrame::ConFrame(RKRConFrame *frame_handle)
    : frame_handle_(frame_handle) {}

inline void ConFrame::cache_data() const {
    if (is_cached_) {
        return;
    }

    // A coordinates-only frame is the eOn trajectory. Filling atoms from
    // the position slab avoids building and freeing a CAtom record per
    // atom. Anything with sections or a non-sequential id uses the
    // general export below, so the atom vector stays the same.
    {
        uint64_t atomic_numbers[16];
        double species_mass[16];
        uint64_t species_count[16];
        uintptr_t n_types = 16;
        double cell[3];
        double angles[3];
        if (rkr_frame_plain_geometry(frame_handle_.get(), atomic_numbers,
                                     species_mass, species_count, &n_types,
                                     cell, angles) == 1) {
            uintptr_t n_atoms = 0;
            const double *xyz = rkr_frame_xyz_f64(frame_handle_.get(), &n_atoms);
            if (xyz != nullptr && n_atoms > 0) {
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
#endif
                atoms_cache_.clear();
                atoms_cache_.reserve(static_cast<size_t>(n_atoms));
                size_t at = 0;
                for (uintptr_t species = 0; species < n_types && at < n_atoms; ++species) {
                    for (uint64_t k = 0; k < species_count[species] && at < n_atoms; ++k, ++at) {
                        atoms_cache_.emplace_back(Atom{
                            atomic_numbers[species],
                            xyz[at * 3],
                            xyz[at * 3 + 1],
                            xyz[at * 3 + 2],
                            static_cast<uint64_t>(at),
                            species_mass[species],
                            false,
                            false,
                            false,
                            false,
                            0.0,
                            0.0,
                            0.0,
                            false,
                            0.0,
                            0.0,
                            0.0,
                            false,
                            0.0,
                            false});
                    }
                }
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic pop
#endif
                if (at != static_cast<size_t>(n_atoms)) {
                    atoms_cache_.clear();
                } else {
                cell_cache_ = {cell[0], cell[1], cell[2]};
                angles_cache_ = {angles[0], angles[1], angles[2]};
                has_velocities_cache_ = false;
                has_forces_cache_ = false;
                has_energies_cache_ = false;
                auto get_and_free_string = [frame_handle = frame_handle_.get()](
                                               bool is_prebox, size_t index) {
                    char *c_str = rkr_frame_get_header_line_cpp(
                        frame_handle, is_prebox, index);
                    if (!c_str) {
                        return std::string();
                    }
                    std::string result(c_str);
                    rkr_free_string(c_str);
                    return result;
                };
                prebox_header_cache_[0] = get_and_free_string(true, 0);
                prebox_header_cache_[1] = get_and_free_string(true, 1);
                postbox_header_cache_[0] = get_and_free_string(false, 0);
                postbox_header_cache_[1] = get_and_free_string(false, 1);
                is_cached_ = true;
                return;
            }
        }
    }
    }

    // Extract the C-struct once for numeric data.
    CFrame *c_frame = rkr_frame_to_c_frame(frame_handle_.get());
    if (!c_frame) {
        throw Error::from_last("Failed to extract CFrame from handle for caching.");
    }

    cell_cache_ = {c_frame->cell[0], c_frame->cell[1], c_frame->cell[2]};
    angles_cache_ = {c_frame->angles[0], c_frame->angles[1],
                     c_frame->angles[2]};

    has_velocities_cache_ = c_frame->has_velocities;
    has_forces_cache_ = c_frame->has_forces;
    has_energies_cache_ = c_frame->has_energies;

    atoms_cache_.reserve(c_frame->num_atoms);
    // The legacy Atom fields (vx/vy/vz, fx/fy/fz, has_velocity,
    // has_forces, is_fixed) carry [[deprecated]] markers so external
    // callers get a compile-time nudge toward velocity()/force() and
    // the per-axis flags. The wrapper still populates them here as the
    // single source of truth that the new accessors read from, so the
    // deprecation warning is suppressed locally.
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
#endif
    for (size_t i = 0; i < c_frame->num_atoms; ++i) {
        const CAtom &c_atom = c_frame->atoms[i];
        atoms_cache_.emplace_back(
            Atom{c_atom.atomic_number, c_atom.x, c_atom.y, c_atom.z,
                 c_atom.atom_id, c_atom.mass, c_atom.is_fixed,
                 c_atom.fixed_x, c_atom.fixed_y, c_atom.fixed_z,
                 c_atom.vx, c_atom.vy, c_atom.vz, c_atom.has_velocity,
                 c_atom.fx, c_atom.fy, c_atom.fz, c_atom.has_forces,
                 c_atom.energy, c_atom.has_energy});
    }
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic pop
#endif

    free_c_frame(c_frame);

    // Cache headers using the flexible FFI that allocates and frees
    // strings. This helper lambda makes the code cleaner and ensures memory is
    // always freed.
    auto get_and_free_string =
        [frame_handle = frame_handle_.get()](bool is_prebox, size_t index) {
            char *c_str =
                rkr_frame_get_header_line_cpp(frame_handle, is_prebox, index);
            if (!c_str) {
                return std::string();
            }
            std::string result(c_str);
            rkr_free_string(c_str);
            return result;
        };

    prebox_header_cache_[0] = get_and_free_string(true, 0);
    prebox_header_cache_[1] = get_and_free_string(true, 1);
    postbox_header_cache_[0] = get_and_free_string(false, 0);
    postbox_header_cache_[1] = get_and_free_string(false, 1);

    is_cached_ = true;
}

inline const std::array<double, 3> &ConFrame::cell() const {
    cache_data();
    return cell_cache_;
}

inline const std::array<double, 3> &ConFrame::angles() const {
    cache_data();
    return angles_cache_;
}

inline const std::vector<Atom> &ConFrame::atoms() const {
    cache_data();
    return atoms_cache_;
}

inline const std::array<std::string, 2> &ConFrame::prebox_header() const {
    cache_data();
    return prebox_header_cache_;
}

inline const std::array<std::string, 2> &ConFrame::postbox_header() const {
    cache_data();
    return postbox_header_cache_;
}

inline bool ConFrame::has_velocities() const {
    cache_data();
    return has_velocities_cache_;
}

inline bool ConFrame::has_forces() const {
    cache_data();
    return has_forces_cache_;
}

inline bool ConFrame::has_displacements() const {
    return frame_handle_ && rkr_frame_has_displacements(frame_handle_.get());
}

inline bool ConFrame::has_spreads() const {
    return frame_handle_ && rkr_frame_has_spreads(frame_handle_.get());
}

inline bool ConFrame::has_energies() const {
    cache_data();
    return has_energies_cache_;
}

inline std::optional<size_t>
ConFrame::atom_index_by_id(uint64_t atom_id) const {
    uint64_t idx = rkr_frame_atom_index_by_id(frame_handle_.get(), atom_id);
    if (idx == UINT64_MAX) {
        return std::nullopt;
    }
    return static_cast<size_t>(idx);
}

inline std::vector<size_t>
ConFrame::atom_id_permutation(const ConFrame &other, bool strict) const {
    const size_t n = rkr_frame_atom_count(frame_handle_.get());
    std::vector<uint64_t> raw(n);
    throw_on_error(rkr_frame_atom_id_permutation(
                       frame_handle_.get(), other.frame_handle_.get(),
                       strict ? 1 : 0, raw.empty() ? nullptr : raw.data(), n),
                   "ConFrame::atom_id_permutation");
    std::vector<size_t> perm(n);
    for (size_t i = 0; i < n; ++i) {
        perm[i] = static_cast<size_t>(raw[i]);
    }
    return perm;
}

inline ConFrame ConFrame::reorder_like(const ConFrame &other, bool strict) const {
    RKRConFrame *raw = rkr_frame_reorder_like(
        frame_handle_.get(), other.frame_handle_.get(), strict ? 1 : 0);
    if (!raw) {
        throw Error::from_last("ConFrame::reorder_like");
    }
    return ConFrame(raw);
}

inline ConFrame ConFrame::subframe(const std::vector<size_t> &indices) const {
    std::vector<uint64_t> rows(indices.begin(), indices.end());
    RKRConFrame *raw =
        rkr_frame_subframe(frame_handle_.get(), rows.data(), rows.size());
    if (!raw) {
        throw Error::from_last("ConFrame::subframe");
    }
    return ConFrame(raw);
}

inline std::vector<std::array<double, 3>>
ConFrame::minimum_image_displacements(const ConFrame &other, bool strict) const {
    const size_t n = rkr_frame_atom_count(frame_handle_.get());
    std::vector<double> raw(n * 3);
    throw_on_error(rkr_frame_minimum_image_displacements(
                       frame_handle_.get(), other.frame_handle_.get(),
                       strict ? 1 : 0, raw.empty() ? nullptr : raw.data(),
                       raw.size()),
                   "ConFrame::minimum_image_displacements");
    std::vector<std::array<double, 3>> out(n);
    for (size_t i = 0; i < n; ++i) {
        out[i] = {raw[i * 3], raw[i * 3 + 1], raw[i * 3 + 2]};
    }
    return out;
}

/// Frame 0 is the reference. Throws on the first frame that disagrees.
inline void check_atom_id_consistency(const std::vector<const ConFrame *> &frames,
                                      bool strict = true) {
    std::vector<const RKRConFrame *> raw;
    raw.reserve(frames.size());
    for (const ConFrame *frame : frames) {
        if (frame == nullptr || frame->get_handle() == nullptr) {
            throw Error(static_cast<int32_t>(RKR_STATUS_NULL_POINTER),
                        "check_atom_id_consistency: null frame", 0, 0);
        }
        raw.push_back(frame->get_handle());
    }
    uint64_t frame_index = 0;
    uint64_t atom_id = 0;
    throw_on_error(
        rkr_frames_check_atom_ids(raw.empty() ? nullptr : raw.data(), raw.size(),
                                  strict ? 1 : 0, &frame_index, &atom_id),
        "check_atom_id_consistency");
}

inline uint32_t ConFrame::spec_version() const {
    return rkr_frame_spec_version(frame_handle_.get());
}

inline std::string ConFrame::metadata_json() const {
    char *json = rkr_frame_metadata_json(frame_handle_.get());
    if (!json)
        return "";
    std::string result(json);
    rkr_free_string(json);
    return result;
}

inline double ConFrame::energy() const {
    return rkr_frame_energy(frame_handle_.get());
}

inline double ConFrame::index_energy() const {
    return rkr_frame_index_energy(frame_handle_.get());
}

inline std::string ConFrame::composition_formula() const {
    char *s = rkr_frame_composition_formula(frame_handle_.get());
    if (!s)
        return "";
    std::string result(s);
    rkr_free_string(s);
    return result;
}

inline double ConFrame::total_mass() const {
    return rkr_frame_total_mass(frame_handle_.get());
}

inline double ConFrame::cell_volume() const {
    return rkr_frame_cell_volume(frame_handle_.get());
}

inline double ConFrame::fmax() const {
    return rkr_frame_fmax(frame_handle_.get());
}

inline uint8_t ConFrame::sections_mask() const {
    return rkr_frame_sections_mask(frame_handle_.get());
}

inline uint32_t ConFrame::index_natoms() const {
    return rkr_frame_index_natoms(frame_handle_.get());
}

inline std::string ConFrame::index_projection_json() const {
    char *s = rkr_frame_index_projection_json(frame_handle_.get());
    if (!s)
        return "{}";
    std::string result(s);
    rkr_free_string(s);
    return result;
}

inline uint64_t ConFrame::frame_index() const {
    return rkr_frame_frame_index(frame_handle_.get());
}

inline double ConFrame::time() const {
    return rkr_frame_time(frame_handle_.get());
}

inline double ConFrame::timestep() const {
    return rkr_frame_timestep(frame_handle_.get());
}

inline uint64_t ConFrame::neb_bead() const {
    return rkr_frame_neb_bead(frame_handle_.get());
}

inline uint64_t ConFrame::neb_band() const {
    return rkr_frame_neb_band(frame_handle_.get());
}

inline std::optional<double> ConFrame::energy_opt() const {
    double v = rkr_frame_energy(frame_handle_.get());
    if (std::isnan(v))
        return std::nullopt;
    return v;
}

inline std::optional<uint64_t> ConFrame::frame_index_opt() const {
    uint64_t v = rkr_frame_frame_index(frame_handle_.get());
    if (v == UINT64_MAX)
        return std::nullopt;
    return v;
}

inline std::optional<double> ConFrame::time_opt() const {
    double v = rkr_frame_time(frame_handle_.get());
    if (std::isnan(v))
        return std::nullopt;
    return v;
}

inline std::optional<double> ConFrame::timestep_opt() const {
    double v = rkr_frame_timestep(frame_handle_.get());
    if (std::isnan(v))
        return std::nullopt;
    return v;
}

inline std::optional<uint64_t> ConFrame::neb_bead_opt() const {
    uint64_t v = rkr_frame_neb_bead(frame_handle_.get());
    if (v == UINT64_MAX)
        return std::nullopt;
    return v;
}

inline std::optional<uint64_t> ConFrame::neb_band_opt() const {
    uint64_t v = rkr_frame_neb_band(frame_handle_.get());
    if (v == UINT64_MAX)
        return std::nullopt;
    return v;
}

inline std::optional<std::string> ConFrame::potential_type() const {
    char *p = rkr_frame_potential_type(frame_handle_.get());
    if (!p)
        return std::nullopt;
    std::string s(p);
    rkr_free_string(p);
    return s;
}

inline std::vector<Bond> ConFrame::bonds() const {
    uint64_t n = rkr_frame_bond_count(frame_handle_.get());
    std::vector<Bond> out;
    out.reserve(static_cast<size_t>(n));
    for (uint64_t idx = 0; idx < n; ++idx) {
        uint32_t i = 0, j = 0;
        uint8_t has_order = 0;
        int32_t order = 0;
        RKRStatus st = rkr_frame_bond_at(frame_handle_.get(), idx, &i, &j, &has_order, &order);
        if (st != RKR_STATUS_SUCCESS)
            throw Error::from_last("rkr_frame_bond_at");
        Bond b;
        b.i = i;
        b.j = j;
        if (has_order)
            b.order = order;
        out.push_back(b);
    }
    return out;
}

inline bool ConFrame::has_bonds() const {
    return rkr_frame_bond_count(frame_handle_.get()) > 0;
}

// --- Implementation of ConFrameWriter methods ---

inline ConFrameWriter::ConFrameWriter(RKRConFrameWriter *raw) {
    writer_handle_.reset(raw);
}

inline ConFrameWriter
ConFrameWriter::round_trip(const std::filesystem::path &path) {
    RKRConFrameWriter *raw =
        create_writer_from_path_round_trip_c(path.string().c_str());
    if (!raw) {
        throw Error::from_last(
            "Failed to create round-trip writer for file: " + path.string());
    }
    return ConFrameWriter(raw);
}

inline ConFrameWriter::ConFrameWriter(const std::filesystem::path &path) {
    writer_handle_.reset(create_writer_from_path_c(path.string().c_str()));
    if (!writer_handle_) {
        throw Error::from_last("Failed to create writer for file: " + path.string());
    }
}

inline ConFrameWriter::ConFrameWriter(const std::filesystem::path &path,
                                      uint8_t precision) {
    writer_handle_.reset(
        create_writer_from_path_with_precision_c(path.string().c_str(), precision));
    if (!writer_handle_) {
        throw Error::from_last("Failed to create writer for file: " + path.string());
    }
}

inline ConFrameWriter::ConFrameWriter(const std::filesystem::path &path,
                                      Compression compression) {
    const std::string p = path.string();
    RKRConFrameWriter *raw = nullptr;
    switch (compression) {
    case Compression::None:
        raw = create_writer_from_path_c(p.c_str());
        break;
    case Compression::Gzip:
        raw = create_writer_gzip_c(p.c_str());
        break;
    case Compression::Zstd:
#if defined(READCON_CORE_HAS_ZSTD)
        raw = create_writer_zstd_c(p.c_str());
        break;
#else
        throw std::runtime_error(
            "Zstd compression requires readcon-core built with the zstd "
            "feature (READCON_CORE_HAS_ZSTD undefined): " +
            p);
#endif
    }
    writer_handle_.reset(raw);
    if (!writer_handle_) {
        throw Error::from_last("Failed to create writer for file: " + p);
    }
}

inline ConFrameWriter::ConFrameWriter(const std::filesystem::path &path,
                                      Compression compression,
                                      uint8_t precision) {
    const std::string p = path.string();
    RKRConFrameWriter *raw = nullptr;
    switch (compression) {
    case Compression::None:
        raw = create_writer_from_path_with_precision_c(p.c_str(), precision);
        break;
    case Compression::Gzip:
        raw = create_writer_gzip_with_precision_c(p.c_str(), precision);
        break;
    case Compression::Zstd:
#if defined(READCON_CORE_HAS_ZSTD)
        raw = create_writer_zstd_with_precision_c(p.c_str(), precision);
        break;
#else
        throw std::runtime_error(
            "Zstd compression requires readcon-core built with the zstd "
            "feature (READCON_CORE_HAS_ZSTD undefined): " +
            p);
#endif
    }
    writer_handle_.reset(raw);
    if (!writer_handle_) {
        throw Error::from_last("Failed to create writer for file: " + p);
    }
}

inline ConFrameWriter::Compression
ConFrameWriter::compression_from_extension(
    const std::filesystem::path &path) {
    const std::filesystem::path ext = path.extension();
    if (ext == ".gz") {
        return Compression::Gzip;
    }
    if (ext == ".zst") {
        return Compression::Zstd;
    }
    return Compression::None;
}

inline void ConFrameWriter::set_canonical(bool on) {
    throw_on_error(rkr_writer_set_canonical(writer_handle_.get(), on ? 1 : 0),
                   "rkr_writer_set_canonical");
}

inline ConFrameWriter::ConFrameWriter(const std::filesystem::path &path,
                                      OpenMode mode)
    : ConFrameWriter(path, mode, std::nullopt) {}

inline ConFrameWriter::ConFrameWriter(const std::filesystem::path &path,
                                      OpenMode mode, uint8_t precision)
    : ConFrameWriter(path, mode, std::optional<uint8_t>(precision)) {}

inline ConFrameWriter::ConFrameWriter(
    const std::filesystem::path &path, OpenMode mode,
    std::optional<uint8_t> precision) {
    if (mode == OpenMode::Append &&
        compression_from_extension(path) != Compression::None) {
        throw std::runtime_error(
            "append is only supported for an uncompressed file: " +
            path.string());
    }
    const std::string p = path.string();
    RKRConFrameWriter *raw = nullptr;
    if (mode == OpenMode::Append) {
        raw = precision ? create_writer_from_path_append_with_precision_c(
                              p.c_str(), *precision)
                        : create_writer_from_path_append_c(p.c_str());
    } else {
        raw = precision ? create_writer_from_path_with_precision_c(p.c_str(),
                                                                   *precision)
                        : create_writer_from_path_c(p.c_str());
    }
    writer_handle_.reset(raw);
    if (!writer_handle_) {
        throw std::runtime_error("Failed to create writer for file: " + p);
    }
}

inline void ConFrameWriter::flush() {
    throw_on_error(rkr_writer_flush(writer_handle_.get()), "rkr_writer_flush");
}

inline std::string
write_frames_to_string(const std::vector<ConFrame> &frames) {
    std::vector<const RKRConFrame *> handles;
    handles.reserve(frames.size());
    for (const auto &frame : frames) {
        handles.push_back(frame.get_handle());
    }
    char *text = nullptr;
    uintptr_t len = 0;
    throw_on_error(rkr_write_frames_to_string(
                       frames.empty() ? nullptr : handles.data(), frames.size(),
                       &text, &len),
                   "rkr_write_frames_to_string");
    std::string out;
    if (text != nullptr) {
        out.assign(text, static_cast<std::size_t>(len));
    }
    rkr_free_string(text);
    return out;
}

/// Rewrite `path`. See `rkr_rewrite_path`. `keep_spare` retains the
/// previous inode as `path.rewrite`, which doubles the bytes on disk.
inline void rewrite_path(const std::string &path, const std::vector<ConFrame> &frames,
                         std::size_t n_threads, bool keep_spare) {
    std::vector<const RKRConFrame *> handles;
    handles.reserve(frames.size());
    for (const auto &frame : frames) {
        handles.push_back(frame.get_handle());
    }
    throw_on_error(rkr_rewrite_path(path.c_str(),
                                    frames.empty() ? nullptr : handles.data(),
                                    frames.size(), n_threads,
                                    keep_spare ? 1 : 0),
                   "rkr_rewrite_path");
}

inline void ConFrameWriter::extend(const std::vector<ConFrame> &frames) {
    if (frames.empty())
        return;

    std::vector<const RKRConFrame *> handles;
    handles.reserve(frames.size());
    for (const auto &frame : frames) {
        handles.push_back(frame.get_handle());
    }

    throw_on_error(
        rkr_writer_extend(writer_handle_.get(), handles.data(), handles.size()),
        "Failed to write multiple frames");
}

// --- Implementation of ConFrameBuilder methods ---

inline ConFrameBuilder::ConFrameBuilder(
    const std::array<double, 3> &cell, const std::array<double, 3> &angles,
    const std::array<std::string, 2> &prebox,
    const std::array<std::string, 2> &postbox) {
    builder_handle_ =
        rkr_frame_new(cell.data(), angles.data(), prebox[0].c_str(),
                      prebox[1].c_str(), postbox[0].c_str(), postbox[1].c_str());
    if (!builder_handle_) {
        throw Error::from_last("Failed to create frame builder.");
    }
}

inline ConFrameBuilder::~ConFrameBuilder() {
    if (builder_handle_) {
        free_rkr_frame_builder(builder_handle_);
    }
}

inline ConFrameBuilder::ConFrameBuilder(ConFrameBuilder &&other) noexcept
    : builder_handle_(other.builder_handle_) {
    other.builder_handle_ = nullptr;
}

inline ConFrameBuilder &
ConFrameBuilder::operator=(ConFrameBuilder &&other) noexcept {
    if (this != &other) {
        if (builder_handle_) {
            free_rkr_frame_builder(builder_handle_);
        }
        builder_handle_ = other.builder_handle_;
        other.builder_handle_ = nullptr;
    }
    return *this;
}

inline ConFrameBuilder ConFrameBuilder::clone() const {
    RKRConFrameBuilder *cloned_handle = rkr_frame_builder_clone(builder_handle_);
    if (!cloned_handle) {
        throw Error::from_last("Failed to clone frame builder.");
    }
    // Construct a placeholder builder (with throwaway cell metadata; the
    // shared ArcArray storage from the source overrides anything the
    // placeholder ctor would have set up) and swap in the cloned handle.
    ConFrameBuilder result({0.0, 0.0, 0.0}, {90.0, 90.0, 90.0});
    free_rkr_frame_builder(result.builder_handle_);
    result.builder_handle_ = cloned_handle;
    return result;
}

inline ConFrameBuilder &
ConFrameBuilder::add_atom(const std::string &symbol, double x, double y,
                          double z, const std::array<bool, 3> &fixed,
                          uint64_t atom_id, double mass,
                          std::optional<std::array<double, 3>> velocity,
                          std::optional<std::array<double, 3>> force) {
    const double *vptr = velocity ? velocity->data() : nullptr;
    const double *fptr = force ? force->data() : nullptr;
    throw_on_error(rkr_frame_add_atom_full(builder_handle_, symbol.c_str(), x,
                                           y, z, fixed[0], fixed[1], fixed[2],
                                           atom_id, mass, vptr, fptr),
                   "Failed to add atom to frame builder");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::add_atom(const std::string &symbol, double x, double y,
                          double z, bool is_fixed, uint64_t atom_id,
                          double mass,
                          std::optional<std::array<double, 3>> velocity,
                          std::optional<std::array<double, 3>> force) {
    return add_atom(symbol, x, y, z,
                    {is_fixed, is_fixed, is_fixed}, atom_id, mass,
                    std::move(velocity), std::move(force));
}

inline ConFrameBuilder &
ConFrameBuilder::with_velocity(const std::array<double, 3> &v) {
    throw_on_error(
        rkr_frame_builder_set_last_velocity(builder_handle_, v.data()),
        "Failed to attach velocity to last atom");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::with_force(const std::array<double, 3> &f) {
    throw_on_error(
        rkr_frame_builder_set_last_force(builder_handle_, f.data()),
        "Failed to attach force to last atom");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::with_displacement(const std::array<double, 3> &d) {
    throw_on_error(
        rkr_frame_builder_set_last_displacement(builder_handle_, d.data()),
        "Failed to attach displacement to last atom");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::with_spread(const std::array<double, 3> &d) {
    throw_on_error(
        rkr_frame_builder_set_last_spread(builder_handle_, d.data()),
        "Failed to attach spread to last atom");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::with_energy(double energy) {
    throw_on_error(
        rkr_frame_builder_set_last_energy(builder_handle_, energy),
        "Failed to attach per-atom energy to last atom");
    return *this;
}

// --- v0.11.0 in-place mutation API impls ------------------------------------

inline size_t ConFrameBuilder::atom_count() const {
    return rkr_frame_builder_atom_count(builder_handle_);
}

inline ConFrameBuilder &
ConFrameBuilder::set_atom_position(size_t i, double x, double y, double z) {
    throw_on_error(
        rkr_frame_builder_set_atom_position(builder_handle_, i, x, y, z),
        "Failed to set atom position");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_atom_velocity(size_t i, const std::array<double, 3> &v) {
    throw_on_error(
        rkr_frame_builder_set_atom_velocity(builder_handle_, i, v.data()),
        "Failed to set atom velocity");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_atom_force(size_t i, const std::array<double, 3> &f) {
    throw_on_error(
        rkr_frame_builder_set_atom_force(builder_handle_, i, f.data()),
        "Failed to set atom force");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_atom_displacement(size_t i,
                                       const std::array<double, 3> &d) {
    throw_on_error(
        rkr_frame_builder_set_atom_displacement(builder_handle_, i, d.data()),
        "Failed to set atom displacement");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_atom_spread(size_t i,
                                       const std::array<double, 3> &d) {
    throw_on_error(
        rkr_frame_builder_set_atom_spread(builder_handle_, i, d.data()),
        "Failed to set atom spread");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_atom_energy(size_t i,
                                                         double energy) {
    throw_on_error(
        rkr_frame_builder_set_atom_energy(builder_handle_, i, energy),
        "Failed to set atom energy");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_atom_fixed(size_t i, const std::array<bool, 3> &fixed) {
    throw_on_error(rkr_frame_builder_set_atom_fixed(
                       builder_handle_, i, fixed[0], fixed[1], fixed[2]),
                   "Failed to set atom fixed flags");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_atom_mass(size_t i, double mass) {
    throw_on_error(rkr_frame_builder_set_atom_mass(builder_handle_, i, mass),
                   "Failed to set atom mass");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_atom_id(size_t i, uint64_t atom_id) {
    throw_on_error(
        rkr_frame_builder_set_atom_id(builder_handle_, i, atom_id),
        "Failed to set atom id");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::clear_atom_velocity(size_t i) {
    throw_on_error(
        rkr_frame_builder_clear_atom_velocity(builder_handle_, i),
        "Failed to clear atom velocity");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::clear_atom_force(size_t i) {
    throw_on_error(rkr_frame_builder_clear_atom_force(builder_handle_, i),
                   "Failed to clear atom force");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::clear_atom_displacement(size_t i) {
    throw_on_error(
        rkr_frame_builder_clear_atom_displacement(builder_handle_, i),
        "Failed to clear atom displacement");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::clear_atom_spread(size_t i) {
    throw_on_error(
        rkr_frame_builder_clear_atom_spread(builder_handle_, i),
        "Failed to clear atom spread");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::clear_atom_energy(size_t i) {
    throw_on_error(rkr_frame_builder_clear_atom_energy(builder_handle_, i),
                   "Failed to clear atom energy");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_positions_from_flat(const std::vector<double> &positions) {
    throw_on_error(rkr_frame_builder_set_positions_from_flat(
                       builder_handle_, positions.data(), positions.size()),
                   "Failed to bulk-set positions");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_forces_from_flat(const std::vector<double> &forces) {
    throw_on_error(rkr_frame_builder_set_forces_from_flat(
                       builder_handle_, forces.data(), forces.size()),
                   "Failed to bulk-set forces");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_displacements_from_flat(
    const std::vector<double> &displacements) {
    throw_on_error(rkr_frame_builder_set_displacements_from_flat(
                       builder_handle_, displacements.data(),
                       displacements.size()),
                   "Failed to bulk-set displacements");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_spreads_from_flat(
    const std::vector<double> &spreads) {
    throw_on_error(rkr_frame_builder_set_spreads_from_flat(
                       builder_handle_, spreads.data(),
                       spreads.size()),
                   "Failed to bulk-set spreads");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_atom_energies_from_flat(const std::vector<double> &energies) {
    throw_on_error(rkr_frame_builder_set_atom_energies_from_flat(
                       builder_handle_, energies.data(), energies.size()),
                   "Failed to bulk-set per-atom energies");
    return *this;
}

inline std::array<double, 3>
ConFrameBuilder::get_atom_position(size_t i) const {
    std::array<double, 3> xyz{0.0, 0.0, 0.0};
    throw_on_error(rkr_frame_builder_get_atom_position(builder_handle_, i,
                                                       xyz.data()),
                   "Failed to read atom position");
    return xyz;
}

inline std::optional<std::array<double, 3>>
ConFrameBuilder::get_atom_velocity(size_t i) const {
    std::array<double, 3> xyz{0.0, 0.0, 0.0};
    bool has_value = false;
    throw_on_error(rkr_frame_builder_get_atom_velocity(builder_handle_, i,
                                                       xyz.data(), &has_value),
                   "Failed to read atom velocity");
    if (has_value) {
        return xyz;
    }
    return std::nullopt;
}

inline std::optional<std::array<double, 3>>
ConFrameBuilder::get_atom_force(size_t i) const {
    std::array<double, 3> xyz{0.0, 0.0, 0.0};
    bool has_value = false;
    throw_on_error(
        rkr_frame_builder_get_atom_force(builder_handle_, i, xyz.data(),
                                         &has_value),
        "Failed to read atom force");
    if (has_value) {
        return xyz;
    }
    return std::nullopt;
}

inline std::optional<std::array<double, 3>>
ConFrameBuilder::get_atom_displacement(size_t i) const {
    std::array<double, 3> xyz{0.0, 0.0, 0.0};
    bool has_value = false;
    throw_on_error(
        rkr_frame_builder_get_atom_displacement(builder_handle_, i,
                                                xyz.data(), &has_value),
        "Failed to read atom displacement");
    if (has_value) {
        return xyz;
    }
    return std::nullopt;
}

inline std::optional<std::array<double, 3>>
ConFrameBuilder::get_atom_spread(size_t i) const {
    std::array<double, 3> xyz{0.0, 0.0, 0.0};
    bool has_value = false;
    throw_on_error(
        rkr_frame_builder_get_atom_spread(builder_handle_, i,
                                                xyz.data(), &has_value),
        "Failed to read atom spread");
    if (has_value) {
        return xyz;
    }
    return std::nullopt;
}

inline std::optional<double>
ConFrameBuilder::get_atom_energy(size_t i) const {
    double value = 0.0;
    bool has_value = false;
    throw_on_error(
        rkr_frame_builder_get_atom_energy(builder_handle_, i, &value, &has_value),
        "Failed to read atom energy");
    if (has_value) {
        return value;
    }
    return std::nullopt;
}

inline double ConFrameBuilder::get_atom_mass(size_t i) const {
    double m = 0.0;
    throw_on_error(rkr_frame_builder_get_atom_mass(builder_handle_, i, &m),
                   "Failed to read atom mass");
    return m;
}

inline double *ConFrameBuilder::positions_data() noexcept {
    return rkr_frame_builder_positions_data(builder_handle_);
}
inline double *ConFrameBuilder::velocities_data() noexcept {
    return rkr_frame_builder_velocities_data(builder_handle_);
}
inline double *ConFrameBuilder::forces_data() noexcept {
    return rkr_frame_builder_forces_data(builder_handle_);
}
inline double *ConFrameBuilder::displacements_data() noexcept {
    return rkr_frame_builder_displacements_data(builder_handle_);
}
inline double *ConFrameBuilder::spreads_data() noexcept {
    return rkr_frame_builder_spreads_data(builder_handle_);
}
inline double *ConFrameBuilder::atom_energies_data() noexcept {
    return rkr_frame_builder_atom_energies_data(builder_handle_);
}
inline double *ConFrameBuilder::masses_data() noexcept {
    return rkr_frame_builder_masses_data(builder_handle_);
}
inline const uint64_t *ConFrameBuilder::atom_ids_data() const noexcept {
    return rkr_frame_builder_atom_ids_data(builder_handle_);
}

inline ConFrameBuilder &
ConFrameBuilder::set_metadata_json(const std::string &metadata_json) {
    throw_on_error(rkr_frame_builder_set_metadata_json(builder_handle_,
                                                       metadata_json.c_str()),
                   "Failed to set builder metadata JSON");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_units(const std::string &units_json) {
    throw_on_error(rkr_frame_builder_set_units(builder_handle_, units_json.c_str()),
                   "Failed to set builder units");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_con_spec_minor(uint32_t minor) {
    throw_on_error(rkr_frame_builder_set_con_spec_minor(builder_handle_, minor),
                   "Failed to set con_spec_minor");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_spec_version(uint32_t version) {
    throw_on_error(rkr_frame_builder_set_spec_version(builder_handle_, version),
                   "Failed to set con_spec_version");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_scalar_metadata(const std::string &key, double value) {
    throw_on_error(rkr_frame_builder_set_scalar_metadata(
                       builder_handle_, key.c_str(), value),
                   "Failed to set builder scalar metadata");
    return *this;
}

inline ConFrameBuilder &
ConFrameBuilder::set_string_metadata(const std::string &key,
                                     const std::string &value) {
    throw_on_error(rkr_frame_builder_set_string_metadata(
                       builder_handle_, key.c_str(), value.c_str()),
                   "Failed to set builder string metadata");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_energy(double energy) {
    throw_on_error(rkr_frame_builder_set_energy(builder_handle_, energy),
                   "Failed to set builder energy metadata");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_frame_index(uint64_t idx) {
    throw_on_error(rkr_frame_builder_set_frame_index(builder_handle_, idx),
                   "Failed to set builder frame_index metadata");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_time(double time) {
    throw_on_error(rkr_frame_builder_set_time(builder_handle_, time),
                   "Failed to set builder time metadata");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_timestep(double dt) {
    throw_on_error(rkr_frame_builder_set_timestep(builder_handle_, dt),
                   "Failed to set builder timestep metadata");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_neb_bead(uint64_t bead) {
    throw_on_error(rkr_frame_builder_set_neb_bead(builder_handle_, bead),
                   "Failed to set builder neb_bead metadata");
    return *this;
}

inline ConFrameBuilder &ConFrameBuilder::set_neb_band(uint64_t band) {
    throw_on_error(rkr_frame_builder_set_neb_band(builder_handle_, band),
                   "Failed to set builder neb_band metadata");
    return *this;
}

inline ConFrame ConFrameBuilder::build() {
    RKRConFrame *frame = rkr_frame_builder_build(&builder_handle_);
    if (!frame) {
        throw Error::from_last(
            "Failed to build frame from builder (null handle or same-symbol mass mismatch).");
    }
    return ConFrame(frame);
}

} // namespace readcon

#endif // READCON_PLUS_PLUS_H
