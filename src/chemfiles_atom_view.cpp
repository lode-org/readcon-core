// Walk a chemfiles frame without the C API shared_allocator.
// chfl_atom_from_frame locks a process-wide map once per atom. The scan
// below reads the atoms already stored on the frame.

#include <cmath>

#include "chemfiles/Frame.hpp"

namespace {

constexpr uint64_t kNameCap = 16;

// ConFrameBuilder::TYPE_MASS_ABS_TOL. 0 stands for no mass.
bool same_mass(double a, double b) {
    return (a > 0.0) == (b > 0.0) && std::abs(a - b) <= 1e-8;
}

bool copy_fit(const std::string& src, char* dst) {
    if (src.size() >= kNameCap) {
        return false;
    }
    src.copy(dst, src.size());
    dst[src.size()] = '\0';
    return true;
}

// A type such as `1` in a LAMMPS file is a number of the force field.
bool is_type_number(const std::string& text) {
    return !text.empty() && text.find_first_not_of("0123456789") == std::string::npos;
}

// The CON symbol: the type, or the name when the type is missing or is only
// a number. Rust has the same rule in `con_symbol`.
const std::string& con_symbol(const std::string& name, const std::string& type_name) {
    static const std::string kMissing = "X";
    if (name.empty()) {
        return type_name.empty() ? kMissing : type_name;
    }
    if (type_name.empty() || (is_type_number(type_name) && !is_type_number(name))) {
        return name;
    }
    return type_name;
}

}  // namespace

// One slice of a frame. `sym_of` is local to the slice (length end-begin).
// Callers merge the small kind tables. A kind is one symbol with one mass, as
// line 9 of a .con file holds one mass per type. An atom without a positive
// mass gets a kind with mass 0, which the caller resolves.
// `canonical[k]` is 1 when an atom of kind k has name == type.
// Status 3 asks for the per-atom walk: a symbol or the table is too large.
extern "C" int rc_chemfiles_classify_range(
    chemfiles::Frame* frame,
    uint64_t begin,
    uint64_t end,
    uint32_t* sym_of,
    char names[][kNameCap],
    double* masses,
    uint8_t* canonical,
    uint32_t max_kinds,
    uint32_t* n_kinds,
    uint32_t* any_extra,
    uint32_t* any_props
) {
    if (frame == nullptr || sym_of == nullptr || names == nullptr || masses == nullptr
        || canonical == nullptr || n_kinds == nullptr || any_extra == nullptr
        || any_props == nullptr || begin > end || end > frame->size()) {
        return 1;
    }
    *n_kinds = 0;
    *any_extra = 0;
    *any_props = 0;
    uint32_t kinds = 0;
    for (uint64_t index = begin; index < end; ++index) {
        const chemfiles::Atom& atom = (*frame)[static_cast<size_t>(index)];
        const std::string& name = atom.name();
        const std::string& type_name = atom.type();
        const std::string& symbol = con_symbol(name, type_name);
        if (name != symbol || (!type_name.empty() && type_name != symbol)) {
            *any_extra = 1;
        }
        if (atom.charge() != 0.0 || atom.properties().size() != 0) {
            *any_props = 1;
        }
        const double mass = atom.mass() > 0.0 ? atom.mass() : 0.0;
        uint32_t kind = kinds;
        for (uint32_t seen = 0; seen < kinds; ++seen) {
            if (same_mass(mass, masses[seen]) && symbol == names[seen]) {
                kind = seen;
                break;
            }
        }
        if (kind == kinds) {
            if (kinds >= max_kinds || !copy_fit(symbol, names[kinds])) {
                return 3;
            }
            masses[kinds] = mass;
            canonical[kinds] = 0;
            kinds += 1;
        }
        if (name == type_name) {
            canonical[kind] = 1;
        }
        sym_of[index - begin] = kind;
    }
    *n_kinds = kinds;
    return 0;
}

// True when every atom in [begin, end) is `symbol`, with that mass, and no
// charge or property. Readers call it on disjoint ranges.
extern "C" int rc_chemfiles_matches(
    chemfiles::Frame* frame,
    uint64_t begin,
    uint64_t end,
    const char* symbol,
    double mass,
    uint32_t* bad
) {
    if (frame == nullptr || symbol == nullptr || bad == nullptr || begin > end
        || end > frame->size()) {
        return 1;
    }
    for (uint64_t index = begin; index < end; ++index) {
        const chemfiles::Atom& atom = (*frame)[static_cast<size_t>(index)];
        const std::string& name = atom.name();
        const std::string& type_name = atom.type();
        const std::string& sym = con_symbol(name, type_name);
        const double found = atom.mass();
        if (sym != symbol || name != sym || (!type_name.empty() && type_name != sym) || atom.charge() != 0.0
            || atom.properties().size() != 0 || (found > 0.0 && found != mass)) {
            *bad = 1;
            return 0;
        }
    }
    *bad = 0;
    return 0;
}

extern "C" int rc_chemfiles_topology_empty(chemfiles::Frame* frame) {
    if (frame == nullptr) {
        return 0;
    }
    const chemfiles::Topology& topo = frame->topology();
    return topo.bonds().empty() && topo.residues().empty() ? 1 : 0;
}

extern "C" int rc_chemfiles_atom_view(
    chemfiles::Frame* frame,
    uint64_t index,
    char* name,
    uint64_t name_cap,
    char* type_name,
    uint64_t type_cap,
    double* mass,
    double* charge,
    uint64_t* nprops
) {
    if (frame == nullptr || name == nullptr || type_name == nullptr || mass == nullptr
        || charge == nullptr || nprops == nullptr || name_cap == 0 || type_cap == 0
        || index >= frame->size()) {
        return 1;
    }
    const chemfiles::Atom& atom = (*frame)[static_cast<size_t>(index)];
    auto copy = [](const std::string& src, char* dst, uint64_t cap) {
        auto n = src.size();
        if (n >= cap) {
            n = static_cast<size_t>(cap - 1);
        }
        if (n > 0) {
            src.copy(dst, n);
        }
        dst[n] = '\0';
    };
    copy(atom.name(), name, name_cap);
    copy(atom.type(), type_name, type_cap);
    *mass = atom.mass();
    *charge = atom.charge();
    *nprops = atom.properties().size();
    return 0;
}
