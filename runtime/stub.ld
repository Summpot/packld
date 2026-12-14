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
    /DISCARD/ : {
        *(.comment .comment.*)
        *(.note .note.*)
        *(.eh_frame .eh_frame.*)
        *(.ARM.exidx* .ARM.extab*)
    }
}
