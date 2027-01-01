/* A minimal, unsigned, single-section XBE for Sol's HLE loader. */
OUTPUT_FORMAT(binary)
SECTIONS {
  .header 0x10000 : {
    LONG(0x48454258)
    . = 0x104;
    LONG(0x10000) LONG(0x1000) LONG(0x3000) LONG(0x178)
    . = 0x11c;
    LONG(1) LONG(0x10200) LONG(0)
    LONG(0xa8fd47ab) /* 0x11000 xor retail entry mask */
    . = 0x130;
    LONG(0x10000)
    . = 0x158;
    LONG(0x5b6c6fb6) /* 0x12f00 xor retail thunk mask */
    . = 0x200;
    LONG(7) LONG(0x11000) LONG(0x2000) LONG(0x1000) LONG(0x2000)
    LONG(0x10300) LONG(0) LONG(0x10400) LONG(0x10402)
    . = 0x300;
    LONG(0x7865742e) BYTE(0x74) BYTE(0)
  }
  .program 0x11000 : {
    *(.entry) *(.text*) *(.rodata*) *(.data*) *(.bss*)
    . = 0x1f00;
    allocate = .; LONG(0x800000a5)
    display = .; LONG(0x80000003)
    stall = .; LONG(0x80000097)
    NtClose = .; LONG(0x800000bb)
    NtCreateFile = .; LONG(0x800000be)
    NtReadFile = .; LONG(0x800000db)
    NtWriteFile = .; LONG(0x800000ec)
    LONG(0)
    . = 0x2000;
  }
  /DISCARD/ : { *(*) }
}
