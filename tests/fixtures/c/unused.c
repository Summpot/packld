extern int cannot_resolve_this(void);
int unused_member(void) {
    return cannot_resolve_this();
}
