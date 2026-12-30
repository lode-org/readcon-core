/* Each native rewriter checks the library that supplies its public C API.
 * The serial and MPI builds have the same soname. Either can satisfy a
 * serial call, so equal output alone does not establish which one ran. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>

__attribute__((constructor)) static void check_readcon_library(void) {
    const char *expected = getenv("READCON_CORE_LIB");
    void *symbol = dlsym(RTLD_DEFAULT, "rkr_library_version");
    Dl_info info;
    struct stat wanted, loaded;

    if (!expected || !symbol || !dladdr(symbol, &info) || !info.dli_fname) {
        fputs("Cannot identify the loaded ReadCon library\n", stderr);
        exit(EXIT_FAILURE);
    }
    if (stat(expected, &wanted) || stat(info.dli_fname, &loaded) ||
        wanted.st_dev != loaded.st_dev || wanted.st_ino != loaded.st_ino) {
        fprintf(stderr, "Expected ReadCon at %s, loaded %s\n", expected, info.dli_fname);
        exit(EXIT_FAILURE);
    }
}
