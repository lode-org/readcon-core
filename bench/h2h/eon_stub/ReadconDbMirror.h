#pragma once
// Benchmark stand-in for eOn's optional readcon-db mirror.
// The real mirror re-reads the file it just parsed or wrote and does not
// change the Matter fields or the bytes of a .con / .convel. Timing it
// would charge eOn for a second copy of the file that ASE and readcon do
// not make. The functions are empty on purpose.

#include <cstddef>
#include <functional>
#include <string>
#include <vector>

namespace eonc::io {

using CorpusDiskFrames = std::function<std::vector<std::string>()>;

inline void mirror_con_corpus(const std::string &) {}

inline bool readcon_db_mirror_ok() { return false; }

inline bool corpus_extend_ok() { return false; }

inline void note_corpus_append(const std::string &, const std::string &,
                               const CorpusDiskFrames &) {}

inline void start_corpus_generation(const std::string &, const std::string &) {}

inline void forget_corpus_generation(const std::string &) {}

inline void flush_corpus_appends() {}

inline std::size_t corpus_buffered_frames(const std::string &) { return 0; }

}  // namespace eonc::io
