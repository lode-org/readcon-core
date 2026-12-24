/* LLD 19 and later leave legacy .ctors uncalled.
   LLD and GNU ld place crtbegin?.o(.ctors) first and crtend?.o(.ctors) last,
   so these two objects bracket .ctors whatever the archive order.
   GNU ld folds .ctors into .init_array except for these two objects,
   so the range between the markers is empty when .ctors already runs. */

typedef void (*rc_ctor)(void);
typedef __UINTPTR_TYPE__ rc_addr;

static void rc_ctors_noop(void) {}

#ifdef RC_CTORS_END
__attribute__((section(".ctors"), used, visibility("hidden"), aligned(sizeof(rc_ctor))))
rc_ctor rc_ctors_end[1] = {rc_ctors_noop};
#else
__attribute__((section(".ctors"), used, visibility("hidden"), aligned(sizeof(rc_ctor))))
rc_ctor rc_ctors_begin[1] = {rc_ctors_noop};
extern __attribute__((visibility("hidden"))) rc_ctor rc_ctors_end[];

__attribute__((visibility("hidden"))) void rc_chemfiles_run_ctors(void) {
    static int ran;
    if (ran)
        return;
    ran = 1;
    rc_ctor *begin = rc_ctors_begin;
    rc_ctor *end = rc_ctors_end;
    __asm__ volatile("" : "+r"(begin), "+r"(end));
    for (rc_ctor *p = end; --p > begin;) {
        rc_ctor fn = *p;
        if (fn != 0 && (rc_addr)fn != ~(rc_addr)0)
            fn();
    }
}

__attribute__((constructor(101), used)) static void rc_chemfiles_ctors_init(void) {
    rc_chemfiles_run_ctors();
}
#endif
