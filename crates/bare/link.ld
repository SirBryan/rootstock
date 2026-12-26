/* One flat file, loaded at `bare::LOAD` and entered at its first byte. Its zeroed data is part of it. */
ENTRY(_start)
SECTIONS
{
  . = 0x40200000;
  .text : { KEEP(*(.text.start)) *(.text .text.*) }
  .rela.dyn : { __rela = .; *(.rela.dyn .rela .rela.*) __rela_end = .; }
  .dynamic : { *(.dynamic) }
  .dynsym : { *(.dynsym) }
  .dynstr : { *(.dynstr) }
  .hash : { *(.hash) }
  .gnu.hash : { *(.gnu.hash) }
  . = ALIGN(65536);
  .data : { *(.rodata .rodata.*) *(.got .got.*) *(.data .data.*) *(.bss .bss.*) *(COMMON) . = ALIGN(65536); BYTE(0) . = ALIGN(4096); }
  /DISCARD/ : { *(.eh_frame .eh_frame_hdr .note .note.* .comment .ARM.*) }
}
