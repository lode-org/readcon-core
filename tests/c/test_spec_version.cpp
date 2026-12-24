// A builder writes the CON major that set_spec_version() names.
#include "readcon-core.hpp"

#include <array>
#include <cstdint>
#include <filesystem>
#include <iostream>
#include <string>
#include <utility>
#include <vector>

namespace {

int failures = 0;

void check(bool ok, const std::string &what) {
    if (!ok) {
        std::cerr << "FAIL: " << what << "\n";
        ++failures;
    }
}

readcon::ConFrameBuilder one_atom() {
    readcon::ConFrameBuilder builder({10.0, 11.0, 12.0}, {90.0, 90.0, 90.0});
    builder.add_atom("Cu", 1.0, 2.0, 3.0, false, 5, 63.546);
    return builder;
}

} // namespace

int main(int argc, char **argv) {
    if (argc != 2) {
        std::cerr << "usage: " << argv[0] << " FILE\n";
        return 2;
    }
    const std::filesystem::path out = argv[1];
    const std::uint32_t current = readcon::rkr_con_spec_version();
    try {
        check(one_atom().build().spec_version() == current,
              "a builder writes the current major by default");
        check(one_atom().set_spec_version(0).build().spec_version() == current,
              "0 names the current major");

        auto builder = one_atom();
        builder.set_spec_version(3);
        check(builder.clone().build().spec_version() == 3, "a clone keeps the major");
        {
            std::vector<readcon::ConFrame> frames;
            frames.push_back(builder.build());
            auto writer = readcon::ConFrameWriter::round_trip(out);
            writer.extend(frames);
            writer.flush();
        }
        const auto parsed = readcon::read_first_frame(out);
        const std::string json = parsed.metadata_json();
        check(parsed.spec_version() == 3, "major 3 after a read, json " + json);
        check(json.find("\"con_spec_version\":3") != std::string::npos,
              "major 3 on line 2, json " + json);
        check(parsed.cell() == std::array<double, 3>{10.0, 11.0, 12.0}, "the cell");
        const auto &atoms = parsed.atoms();
        check(atoms.size() == 1 && atoms[0].x == 1.0 && atoms[0].y == 2.0 &&
                  atoms[0].z == 3.0 && atoms[0].atom_id == 5,
              "the atom");

        bool refused = false;
        try {
            builder.set_spec_version(3);
        } catch (const readcon::Error &) {
            refused = true;
        }
        check(refused, "a builder that build() consumed refuses the call");

        refused = false;
        try {
            one_atom().set_spec_version(current + 1).build();
        } catch (const readcon::Error &) {
            refused = true;
        }
        check(refused, "build() refuses a major above the current one");
    } catch (const std::exception &ex) {
        std::cerr << "exception: " << ex.what() << "\n";
        return 1;
    }
    if (failures != 0) {
        std::cerr << failures << " check(s) of the written major failed\n";
        return 1;
    }
    return 0;
}
