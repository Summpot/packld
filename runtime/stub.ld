SECTIONS {
    . = 0;
    .text : {
        *(.text.entry)
        *(.text .text.*)
    }
    .rodata : ALIGN(8) {
        *(.rodata.pkcfg)
        *(.rodata .rodata.*)
    }
    /* Keep the linker's PIE metadata outside the flat stub. */
    .dynsym : { *(.dynsym) }
    .gnu.hash : { *(.gnu.hash) }
    .hash : { *(.hash) }
    .dynstr : { *(.dynstr) }
    /DISCARD/ : {
        *(.comment .comment.*)
        *(.note .note.*)
        *(.eh_frame .eh_frame.*)
        *(.ARM.exidx* .ARM.extab*)
    }
}
