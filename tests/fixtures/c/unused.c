#ifdef UNUSED_MIB
__attribute__((section(".bench"))) const unsigned char padding[UNUSED_MIB * 1048576] = {42};
#endif

extern int cannot_resolve_this(void);
int unused_member(void) {
    return cannot_resolve_this();
}
