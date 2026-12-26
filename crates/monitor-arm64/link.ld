/* The monitor, linked at the address it gives itself (`start.rs`). It is loaded elsewhere, at a multiple of 2 MiB, and
   entered at its first byte with the MMU off: until that is on, its code takes no address but relative to itself. Its
   zeroed data is part of the file. */
ENTRY(_start)
SECTIONS
{
  . = 0xffff207fc0000000;
  __image = .;
  .text : { KEEP(*(.text.start)) *(.text .text.*) }
  . = ALIGN(4096);
  .data : { *(.rodata .rodata.*) *(.got .got.*) *(.data .data.*) *(.bss .bss.*) *(COMMON) . = ALIGN(4096); BYTE(0) . = ALIGN(4096); }
  __end = .;
  /DISCARD/ : { *(.eh_frame .eh_frame_hdr .note .note.* .comment .ARM.*) }
}
