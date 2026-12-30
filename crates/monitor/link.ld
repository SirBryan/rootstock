/* The monitor, linked at 0 and moved to its place by its own relocations. Three parts by permission, each on pages of
   its own; `flat` in run-vm makes the file of `abi::Image` of it. */
ENTRY(_start)
PHDRS { text PT_LOAD FLAGS(5); ro PT_LOAD FLAGS(4); rw PT_LOAD FLAGS(6); dynamic PT_DYNAMIC FLAGS(6); }
SECTIONS
{
  . = 0;
  __image = .;
  .text : { KEEP(*(.text.start)) *(.text .text.*) } :text
  . = ALIGN(4096);
  __ro = .;
  .rodata : { *(.rodata .rodata.*) } :ro
  .rela.dyn : { __rela = .; *(.rela.dyn .rela .rela.*) __rela_end = .; } :ro
  .dynsym : { *(.dynsym) } :ro
  .dynstr : { *(.dynstr) } :ro
  .hash : { *(.hash) } :ro
  .gnu.hash : { *(.gnu.hash) } :ro
  . = ALIGN(4096);
  __rw = .;
  .data.rel.ro : { *(.data.rel.ro .data.rel.ro.*) } :rw
  .dynamic : { *(.dynamic) } :rw :dynamic
  .got : { *(.got .got.*) } :rw
  .data : { *(.data .data.*) } :rw
  .bss : { *(.bss .bss.*) *(COMMON) } :rw
  . = ALIGN(4096);
  __end = .;
  /DISCARD/ : { *(.eh_frame .eh_frame_hdr .gcc_except_table .gcc_except_table.* .note .note.* .interp .comment) }
}
/* QEMU loads it at 1 MiB and has its heap from 16 MiB on, and refuses one that takes more. Here it may have 256 KiB less than that, so
   that a build says it before a start does. `run-vm` has room for any size. */
ASSERT(__end <= 0xf00000 - 0x40000, "the monitor and its statics leave less than 256 KiB of the 15 MiB that QEMU has for it")
