/* The last 128 KiB below 4 GiB, where a PC has its first program. The CPU begins 16 bytes before the end, in 16-bit code that
   reaches the last 64 KiB. Nothing here is ever written: the program has its own places in the memory. */
ENTRY(reset)
SECTIONS
{
  . = 0xfffe0000;
  .text : { *(.text .text.*) }
  .rodata : { *(.rodata .rodata.*) *(.data.rel.ro .data.rel.ro.*) *(.got .got.*) }
  .written : { *(.data .data.*) *(.bss .bss.*) *(COMMON) }
  ASSERT(SIZEOF(.written) == 0, "nothing can be written here")
  . = 0xfffff000;
  .start : { KEEP(*(.start)) }
  . = 0xfffffff0;
  .reset : { KEEP(*(.reset)) }
  /DISCARD/ : { *(.eh_frame .eh_frame_hdr .note .note.* .comment .dynamic .dynsym .dynstr .hash .gnu.hash .interp) }
}
