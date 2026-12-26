# Interfaces

How the parts of the translator meet. A change here is a commit of its own, read by whoever works on either side of the call. Everything else inside a crate is
free to change. First version, 2026-12-26; **bold** marks what is fixed from today, the rest may move until its two sides run together.

## 1. The whole in ten lines

QEMU starts a KVM virtual machine whose one program is the **monitor**. macOS's memory is the VM's memory. The monitor runs in ring 0, turns ARM code into x86-64
code with the **translator**, and lets it run on the CPU: ARM programs (EL0) in ring 3, the ARM kernel (EL1) in ring 0. A guest address is used as it is, so an ARM
load is one x86 load. The x86 page tables are filled by the monitor from the ARM ones, page by page, when first touched. Devices stay in QEMU.

The same translator runs in an ordinary Linux process for tests, and later on macOS's x86-64 kernel.

## 2. Crates

| Crate | Owns | `no_std` |
|---|---|---|
| `a64` | ARM word to typed instruction; what it reads, writes, and whether it can fault | yes |
| `unit` | What passes from the translator to the cache and the monitor: `Unit` and all it is made of, `Ctx`, `SpaceId`, the ids of runtime entries. No logic but a structure check | yes, `alloc` |
| `state` | The guest CPU in memory, the register plan, flags forms | yes |
| `xlate` | Instructions in, a `Unit` out: x86 bytes, entries, side table, relocations | yes, `alloc` |
| `cache` | Units placed in memory: keys, lookup tables, links, dropping, reuse of space; the file form | yes, `alloc` |
| `runtime` | The loop around units: finds, makes, links and enters them, does what stubs ask for, turns faults and interrupts into the exact ARM state. The `Host` and `Translate` traits | yes, `alloc` |
| `mmu` | Reading ARM page tables; each vCPU's x86 tables that stand for them; what a TLBI drops, and the wait for it. Pure logic over a trait for the machine | yes |
| `gic` | GICv3 distributor, redistributors, CPU interface. Pure logic | yes |
| `inplace` | For arm64 hosts ([how](arm64-host.md)): which instructions the host's CPU can't do, and what takes their place. Pure logic | yes |
| `monitor` | The program: start, x86 tables, vectors, system registers, exceptions, timers, all vCPUs, devices' exits | yes, own allocator |
| `monitor-arm64` | The same program for arm64 hosts, by `inplace` instead of the translator: start, page tables, copies of code and their stubs, all vCPUs | the program |
| `abi` | What QEMU (or `run-vm`) and the monitor share; writes the C header | yes |
| `linux-user` | What a static arm64 Linux program needs around its code: loading its file, its first stack, the answers to its system calls | no |
| `run-user` | Test host: a Linux process that runs units on given state and memory, and static ARM programs. On an arm64 host it runs them in place, by `inplace` | no |
| `run-vm` | Test host: a small KVM machine for the monitor, with a UART and a timer, no QEMU | no |
| `speed` | Small programs run by this CPU and translated from ARM, side by side: `cargo xtask speed` | the programs |
| `a64-tests` | Instruction cases, the recorder that runs them on a real ARM chip, the comparer | no |
| `litmus` | Litmus tests of the order of memory as data: what each vCPU runs, and which outcomes ARM forbids | yes |
| `bare` | Small ARM programs without an operating system, for `run-vm` and QEMU, and what a real ARM chip made of them | the library, yes |
| `run-hv` | Runs `bare` on an ARM Mac's own CPU, under Apple's hypervisor | no |

`mmu`, `gic`, `cache` and `a64` have no unsafe entry to hardware, so their tests run in an ordinary process on any host.

## 3. Register plan and state (`state`)

**Host registers while ARM code runs:**

| Host | Holds |
|---|---|
| `rsp` | The return stack: pairs of (ARM return address, host return address). Never an ARM value. One stack for EL0 and another for EL1 (rule 5). All interrupt vectors switch stacks, so it needs no room below it |
| `rbp` | `&Cpu + 128` |
| `rax`, `rcx`, `rdx` | Scratch inside one ARM instruction |
| 8 of the other 11 | ARM registers, as the `Plan` says, wherever code goes from one unit to another |
| the last 3 | Nothing there. Inside a unit, the ARM registers that it uses most among the rest: the unit's **own** ones |
| `xmm0`, `xmm14`, `xmm15`, and `k1` with AVX-512 | Scratch inside one ARM instruction. Upper halves of `ymm` too. Their 128 bits may pass something from one instruction to the next in a straight run, so whoever goes on in a unit gives all of `Frame.v` back |
| the other 13 `xmm` (29 with AVX-512) | ARM V registers, as the `Plan` says |
| `gs` base | The monitor's per-vCPU data. Translated code does not use it |
| `EFLAGS` | ARM flags, between a flag-setting instruction and its use, as the side table says. DF is 0. AC is the inverse of PAN in ring 0 (section 8) |
| `MXCSR` | Follows FPCR; set by the FPCR write. Its flags are part of FPSR. Exceptions are masked, but for those after which x86's answer is not ARM's (section 6) |

**No legacy SSE form anywhere.** Every vector instruction in units, ways, stubs and the monitor has a VEX or EVEX
prefix. On Intel's large cores each change between one that has none and one that has takes about 80 ns, from the first
instruction that writes more than 128 bits, be they zeros, up to a `vzeroupper`. That is measured on a 13th-generation
Core; Zen 4 has no such cost. SHA's instructions have no other form, so a `vzeroupper` comes before them, and no upper
half is in use there. Rust's code in an ordinary program is of the legacy form: `run-user` runs a `vzeroupper` on the way
out to it. The monitor's target has no vector registers for Rust. `a64_tests::places` holds units to this, and `cargo
xtask check` the inline assembly.

```rust
/// One vCPU: three parts at fixed distances, so `rbp` reaches all of them in ring 0. The vCPUs lie one after the other in guest-physical memory.
#[repr(C)] pub struct Vcpu { pub cpu: Cpu, pub shown: Shown, pub private: Private }

/// The only part ring 3 can write.
#[repr(C, align(4096))]
pub struct Cpu {
    pub x: [u64; 31], pub sp: u64,        // sp: the current one
    pub v: [[u64; 2]; 32],
    pub qc: [u64; 2],                     // FPSR.QC is set if any bit is; `Cpu::fpsr()` puts the two together
    pub scratch: [u64; 8],
    pub flags: Flags,                     // in the saved form of section 3.1
    pub pc: u64,                          // valid outside translated code only
    pub tpidr_el0: u64,
    pub fpcr: u32, pub fpsr: u32,
    pub excl_addr: u64, pub excl_val: [u64; 2],   // LDXR's address and what it read; u64::MAX: the monitor is open
    pub dit: u64,                         // PSTATE.DIT at EL0, as MRS has it; at EL1 it is with the rest in `Private`
}
/// Ring 3 can only read it.
#[repr(C, align(4096))]
pub struct Shown {
    pub lookup: u64,                      // the address of the program's own table, for ring 3; ring 0's are in `Private`
    pub lookup_mask: u64,
    pub second: u64, pub second_mask: u64,   // the table of its region, for the region's units
    pub parts: Parts,                     // a byte for each 32 MiB of the low half, not 0 where the region's code may be entered (section 9, rule 10)
    pub tpidrro_el0: u64,
    pub cntvct_offset: u64, pub cntvct_mul: u64,
}
/// Ring 3 has no address for it.
#[repr(C, align(4096))]
pub struct Private {
    pub ctx: Ctx,
    pub pan: u64,                         // PSTATE.PAN, 0 or 1: the truth, which AC follows
    pub pending: u32,                     // work for the next runtime entry
    pub lookup: u64, pub lookup_mask: u64, pub second: u64, pub second_mask: u64,
    pub tpidr_el1: u64,
    pub low_end: u64,                     // units do LDTR and STTR below it: 0 or 2^47 (section 8)
    pub unfinished: u64,                  // not 0: the next `dsb` has maintenance to finish (section 9, rule 7)
    pub recalled: u64,                    // the page of EL1's last `ic ivau`, if no `dsb` came since (rule 8), or 1
    pub own_code: bool,                   // EL1 runs code of one space alone, or has its table: the runtime's note, which says whether the space it is in matters (rule 10)
    pub may_switch: u64,                  // 1: units of EL1 may note a write of a TTBR and go on, if PAN is set (section 8)
    pub switched: u64,                    // 1: one has, and the host has not seen to it yet
    pub ready: [Ready; 2],                // of EL0 and EL1: what a host needs to go there by itself (section 6)
    pub regs: [u64; 256],                 // all other system registers, by `el1::Place`
}
/// `ctx`: what the level's current lookup table is for. `returns`: its `rsp`, or 0: only the runtime may enter code of that level.
#[repr(C)] pub struct Ready { pub ctx: Ctx, pub returns: u64 }
/// Read by one aligned 16-byte `vmovdqa` into a scratch register, and written by `lock cmpxchg16b`: two loads could pair one entry's
/// address with the next one's code.
#[repr(C, align(16))] pub struct Entry { pub pc: u64, pub host: u64 }  // an empty one holds an address of another entry: a branch may go to any address, odd ones too

/// Where each ARM register lives. Its number is part of every key and file.
pub struct Plan { pub id: u32, pub map: RegisterMap, pub features: Features }
pub struct RegisterMap { pub x: [Home; 32], pub v: [Home; 32] }  // of `unit`, as units have maps of their own
pub enum Home { Reg(u8), Slot, Smallest(u8) }   // Slot: its place in Cpu. Smallest: nowhere, it is the smallest byte in this register of the host, which a stop works out
```

**One plan at a time per machine** in the first version. A unit may move registers about inside itself (loops, functions), but is entered and left in the plan, and its side
table tells where each register is in between. An instruction that needs more than the scratch registers (`cmpxchg16b`) first stores what is in the others to its place in `Cpu`, as a row of its own, and
goes on in a row whose map says so.

**A unit's own registers.** What a unit puts into them it takes from the vCPU and gives back there itself. For each part of the unit (all of it, or a loop) `xlate::maps` picks the
registers that have a home in it. A home that the plan gave to another register may be taken as well, if that pays for the two moves at each border. Then, at each place in the code:
- **A register is loaded where it is read before it is written**, and not at a border because the unit may want it later. A register that is written first is never loaded.
- **It is stored at a border if it may have changed since the last one**, or on the way into a loop that only reads it, so that it is not stored there each time round. A border is a call, a return, a branch out of the unit, a branch through a register that the
  unit doesn't know, and a stub that leaves it.
- **Behind a call the unit starts with the plan again**: the load comes in front of the first use, or on the way into the loop that has it. This is code of the return point, which belongs to the caller.
- **Where ways meet**, all of them bring the same registers: those with a home there that one of the ways has and that are read before they are written or a border comes. One that is written first comes along if the way that is taken most has it, so that it isn't stored for nothing. What else has changed is stored first.

So nothing about a unit's own registers is known to another unit, and links, drops and a callee that is translated again need no check for it. Rules 1 and 2 hold as they stand: the map of a row says for
every ARM register whether its value is in the host register or in the vCPU, at each host instruction, so faults, interrupts and `Row` need nothing new. **No register is taken for dead by the ABI**: a
temporary that a function leaves behind is stored at its border, since a debugger, a signal handler or code that is not a compiler's may read it.

**The virtual counter** is `(tsc * cntvct_mul >> 32) + cntvct_offset`. **Open:** that is right only where the host's time stamp counter is stable. Where the host's Linux calls it unstable, KVM
moves each vCPU's as it is scheduled, the vCPUs drift apart by microseconds, and XNU panics on time that runs backwards. There the monitor needs a clock that never does, between vCPUs too.

### 3.1 Flags

```rust
/// Where NZCV is at some point of a unit.
pub enum FlagsAt { Saved, Borrow, Carry, Logic, FpCompare { swapped: bool }, SavedAnd(HostFlags) }
```
`Borrow`: in EFLAGS as x86's `cmp` leaves them (CF is the inverse of C). `Carry`: as `add` leaves them. `Logic`: C and V are 0. `state` has
`fn to_arm(at: FlagsAt, saved: u32, eflags: u64) -> u32`, its inverse `to_eflags`, and `fn from_arm(nzcv: u32) -> u32`, and nobody else interprets the saved form.

## 4. Decoder (`a64`) and instruction tests (`a64-tests`)

```rust
pub fn decode(word: u32) -> Inst;             // never fails: Inst::Undefined
/// Copy, at most 16 bytes. Grouped by meaning, with an operation enum inside each group.
pub enum Inst { /* ... */ Sve(u32), Sme(u32), Amx(u32), Undefined(u32) }
pub struct Reg(pub u8);                       // 0-30; 31 is SP, 32 is ZR, so an operand says which it is
pub struct V(pub u8);
pub struct SysReg(pub u16);                   // op0:op1:CRn:CRm:op2 as in the encoding, bits 20..5; named constants
impl Inst {
    pub fn flow(&self) -> Flow;               // Next, Jump(i64), Cond(i64), Call(i64), JumpReg, CallReg, Ret, Exception
    pub fn uses(&self) -> Mask; pub fn defs(&self) -> Mask;   // X0-X30, SP, V0-V31, and each of N Z C V
    pub fn conditions(&self) -> u16;          // the conditions read, by number; ADC and SBC count as Cs
    pub fn access(&self) -> Option<Access>;   // bytes, load or store, write-back, ordered, as-user; None: cannot fault on data
                                              // DC ZVA: 64 bytes (`ZVA_BYTES`), so the guest's DCZID_EL0 says 64. DC and IC by address: 0
    pub fn need(&self) -> Need;               // LSE, PAuth, FP16, ...: undefined where the guest's ID registers lack it
}
```
Immediates and offsets are resolved, in bytes. **Displacements are relative; the decoder never needs an address.** Aliases are the base operation. SYS, TLBI, DC, IC and AT are one
variant with a helper that names the operation.

**The tests** hold any implementation to what a real ARM chip did, through one trait:

```rust
pub const WINDOW_AT: u64 = 0x100_0000_0000;                                     // the window's guest address
pub const CODE_AT: u64 = 0x100_0000_8000;                                       // the words', outside the window, where a literal load reaches it
pub struct State { pub x: [u64; 31], pub sp: u64, pub pc: u64, pub nzcv: u32, pub v: [u128; 32], pub fpcr: u32, pub fpsr: u32 }
pub struct Window<'a> { pub at: u64, pub bytes: &'a mut [u8; 16384] }            // an access outside it faults
pub enum Outcome { Done, Undefined, Fault { va: u64, write: bool }, Exception(u32), Endless }   // Exception with ESR's syndrome; Endless: took too long, so it is wrong
pub trait Machine { fn run(&mut self, words: &[u32], state: &mut State, memory: &mut Window<'_>) -> Outcome; }   // a word, or a short sequence
```

`answers::recording(group)` is what an M3 answered to some 30 cases of each encoding, in the groups integer, memory, float and vector. `compare::compare(&mut machine, recording, &table, wanted)`
runs them on a `Machine` and says for each encoding how many came out otherwise, with the first as text, and how many the machine calls undefined. The cases are made from the encoding's name and
a number, so the file holds answers alone: a change to how they are made needs a new recording (`record`, on an ARM Mac), and a test says so. Recording holds `uses`, `defs` and `access` to the chip too.

**Blocks** hold what a translator does between instructions: flags kept in EFLAGS or dropped, pairs done as one, branches, loops, the return stack. `block::Maker::block(kind, number)` makes a program of
4 to about 45 instructions that share some registers, with loops, calls and accesses to the window. `block::trace` runs its instructions one at a time, and the recording has a hash of each trace as the chip
made it, over the registers after every instruction. So a machine whose trace has that hash knows every state in between, and `compare_blocks` holds the block as a whole to it. A block that comes out otherwise
is told without the instructions that the mistake does not need. `compare_disturbed` also interrupts it after each host instruction in turn, and again and again in one run, or has each access fault once, and once for each page of 4 KiB:
what is found then must be the state between two instructions. What a unit must not count on afterwards is overwritten: the upper halves of `ymm`, and `k0` to `k7`; and, by the runtime of every build with debug assertions, the places in `Vcpu` of registers that the unit has in the host's. `compare_program` does all of
this with any `Case`. A `Machine` takes part in that as `Disturbed`:

```rust
pub enum Disturbance { Interrupt(u32), Interrupts(u32), Faults, Pages }          // after so many host instructions, once or often; every access once, or once for each page
pub trait Disturbed: Machine {
    fn run_disturbed(&mut self, words: &[u32], state: &mut State, memory: &mut Window<'_>, by: Disturbance, seen: &mut dyn FnMut(&State, &[u8; 16384])) -> Outcome;
}
```

## 5. Translator (`xlate`)

```rust
pub struct Request<'a> {
    pub words: &'a [u32],     // the ARM page (or a function that spans pages, when translating ahead of time)
    pub entry: u32,           // index to start from
    pub ctx: Ctx,
    pub tagged: &'a [u16],    // words that have met addresses with a tag
    pub plan: &'a Plan,
    pub limit: u32,           // ARM instructions at most
}
pub type Peek<'a> = dyn FnMut(i64, &mut [u8]) -> bool + 'a;           // reads guest memory so many bytes from words[0]; false: it can't be read
pub fn translate(r: &Request, peek: &mut Peek, out: &mut Unit);       // an unknown word becomes Stub::Undefined

/// What a translation depends on beyond the bytes. A new dependency is a new bit here, never an assumption.
#[repr(transparent)] pub struct Ctx(pub u32);  // el1, fp_trapped, tbi (TCR_EL1.TBI0: data addresses of the low half have a tag), single_step, three of FPCR, wxn (SCTLR_EL1.WXN: which code may run), page size, the guest's feature set number

pub struct Unit {
    pub code: Vec<u8>,
    pub used: Vec<Range<u32>>,        // the words read: what must not change
    pub entries: Vec<EntryPoint>,     // { word: u32, host: u32 }, each entered in the plan with flags Saved
    pub side: Vec<Row>,               // sorted by host offset
    pub maps: Vec<RegisterMap>,       // the register maps that rows name, beside the plan
    pub exits: Vec<Exit>,             // { host: u32, target: Target }: direct branches that leave, a `jmp`, `call` or conditional jump by 4 bytes each, patchable: host is the opcode's last byte, and host + 1 is 4-aligned
    pub relocs: Vec<Reloc>,
}
pub enum Reloc { GuestPc { at: u32, add: i64 }, Stub { at: u32, id: Stub }, Known { at: u32, id: u32 },
                 Region { at: u32, add: u32 } }          // 4 bytes that are `add` more in a unit of a region, which looks into `second` and not into `lookup`
```

- **A unit has no address in it but by a relocation.** The same bytes serve every slide, every process and the file.
- **What `peek` gives is a hint.** It is for the tables of a compiler's switches, whose cases then are in one unit. Memory may be another one a moment later, or in another space that shares the
  unit, so a unit is right whatever `peek` said: a branch compares the address it computed with those it knows, and looks up any other. What was peeked is no part of `used`, and the file
  keeps nothing of it. False for what would fault, for devices, and where there is no memory behind the words, as ahead of time.
- **`tagged` is a hint too**: words of the page, in order, that have met addresses with a tag in the top byte. x86 has no page for these, so each such access is done by hand, which takes microseconds.
  In a context with `tbi`, a unit takes the tag out before the accesses at these words, and before any other from the same base register. As most pointers have no tag, the others pay nothing.
  Such a unit is right for an address without a tag as well, so `tagged` is part of no key, and nobody has to know which of the two a unit is. An address of the high half stays as it is, and what is
  written back or noted as an exclusive's address has the tag.
- **A unit reads words of one 16 KiB page only**, when made at run time. Ahead of time it may span pages; then its key holds all of them.
- **Signing a pointer gives the pointer, and checking one gives it back, always.** Speed is worth more here than the protection. The guest still sees pointer authentication in its identity
  registers, as arm64e code asks for it. PACGA gives a cheap mix of its operands: the same for the same ones, and otherwise different, as those who compare its results expect. The key is left out, as ring 3 has no address for it.
  XPACI and XPACD take away what a CPU does where TCR_EL1.TBI1 is 0, as macOS has it.
  Under QEMU, macOS 26 starts to its desktop and runs Safari with plain signatures; PACGA was Arm's own there.
- **A direct branch out of a unit goes through a `jmp` of its own**, and only that is linked. Linking the `call` or `jcc` itself takes up to 4 % fewer instructions and no fewer cycles, as these CPUs
  follow a jump they know at next to no cost.
- **A unit changes no guest-visible state it did not get from the ARM code**, and calls nothing but stubs.

```rust
/// One ARM instruction's (or fused group's) host range. Rule 1 of section 9 is written in these.
pub struct Row { pub host: u32, pub word: u32, pub len: u8, pub flags: FlagsAt, pub map: MapId, pub commit: u16 }
pub fn locate(side: &[Row], host: u32) -> Option<&Row>;
```

**Stubs**: where translated code asks the runtime. `call` with `rax`, `rcx`, `rdx` as arguments and results; every other register is kept unless the table says otherwise.

| Stub | Meaning |
|---|---|
| `Lookup` | `rax` = ARM address: find or make code, jump there. The host may look into tables first, which may change `rcx`, `xmm0` and the flags |
| `Walk` | The same behind a gate that was shut (section 7): the tables are not asked, as what they have is not for this vCPU. No unit names it |
| `Link(exit)` | A direct branch not yet linked |
| `Svc`, `Hvc`, `Brk`, `Undefined`, `Eret` | Exceptions, with exact state. At `Svc` and `Eret` all registers are where the plan has them and NZCV is saved, and at `Svc` `rax` is the ARM address behind it and `edx` its immediate: enough to go on in another unit without a look at this one |
| `FloatTrapped` | The same, for every instruction with a V register and MRS and MSR of FPCR and FPSR, in a unit whose `Ctx` has `fp_trapped`: CPACR_EL1.FPEN |
| `SysRead`, `SysWrite` | A system register that is more than a word of `Vcpu`; also FPSR, a write of FPCR, and `MSR` of an immediate |
| `Tlbi`, `Ic`, `Dc`, `At` | Maintenance |
| `DsbIsh` | Where queued maintenance must be finished: in EL1 only if `Private.unfinished` says so; `DMB` is emitted inline, and `ISB` is nothing (rule 7) |
| `Wfi`, `Wfe`, `Sev`, `Yield` | Waiting |
| `Op(n)` | A rare operation done in Rust: `fn(&mut Cpu, word: u32)`, no memory access. `n` is below 1024; `Op(0)` is all that the instruction does |
| `Mem(n)` | A rare memory form: does its accesses through `Memory::read`/`write`. `n` is below 1024; `Mem(0)` is all that the instruction does |

## 6. What a host gives (`Host`)

The monitor, `run-user` and `run-vm`'s test monitor each implement this, so the loop around units is written once, in `runtime`. It keeps the ARM registers in `Vcpu` whenever it asks the host
something, with `pc` at the instruction in question.

```rust
pub enum Next { Resume, Goto(u64), Leave }   // Resume: after the instruction, or for a fault the same again; Goto: at this ARM address, in the new context
pub enum AfterFault { Next(Next), ByHand }   // ByHand: the runtime has the instruction done through `read` and `write`, and goes on behind it
/// The CPU's registers, raw, as a host's assembly saves and loads them. What they mean is the runtime's to say.
#[repr(C, align(64))] pub struct Frame { pub v: [[u64; 2]; 32], pub gpr: [u64; 16], pub rip: u64, pub eflags: u64, pub mxcsr: u64 }
pub enum Left { Stub(Stub), Fault(Option<Access>), Float, Interrupted }                // why translated code stopped; None: the CPU told no address
pub struct Access { pub va: u64, pub write: bool }                                      // the first address that failed
/// All that an instruction done by hand needs: `xlate::access` takes it, on an arm64 host too.
pub trait Memory {
    fn read(&mut self, vcpu: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64>;         // the error: the first address that failed; then nothing was read
    fn write(&mut self, vcpu: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64>;
    /// One step against other vCPUs: stores the lowest `bytes` of `new` if memory holds those of `old`; what memory held.
    fn exchange(&mut self, vcpu: &Vcpu, va: u64, bytes: usize, old: u128, new: u128) -> Result<u128, Undone>;
}
pub trait Host: Memory {
    unsafe fn enter(&mut self, vcpu: &mut Vcpu, frame: &mut Frame) -> Left;             // loads the frame, runs, saves it again
    fn empty_returns(&self, el1: bool) -> u64;                                          // rsp at the sentinel pair of that level's stack
    fn space(&mut self, vcpu: &Vcpu) -> SpaceId;                                        // `SpaceId::FLAT` while the MMU is off; in EL1 see rule 10 of section 9
    /// Walks with execute permission for the current context.
    fn code_page(&mut self, vcpu: &Vcpu, va: u64) -> Result<CodePage, Fault>;
    /// Copies the words of the page that `code_page` has just found with volatile reads, by its frame: other vCPUs may be writing it, and all that is
    /// made of it, or compared with it, comes from the one copy. Asked only when the cache has no unit there: in a start of Linux, after a third of the walks.
    fn copy_code(&mut self, vcpu: &Vcpu, page: &CodePage, to: &mut [u32; 4096]) -> Result<(), Fault>;
    fn peek(&mut self, vcpu: &Vcpu, va: u64, to: &mut [u8]) -> bool;                    // RAM as the context may read it, for `Peek`; never a device, never a fault
    fn target(&self, vcpu: &Vcpu, pc: u64) -> u64;                                      // the PC after a jump to `pc`: without a tag
    fn exception(&mut self, vcpu: &mut Vcpu, e: Exception) -> Next;                     // svc, hvc, brk, undefined, eret, no code at pc, unaligned access
    fn data_fault(&mut self, vcpu: &mut Vcpu, va: u64, write: bool) -> AfterFault;
    fn sys_read(&mut self, vcpu: &mut Vcpu, r: SysReg) -> Option<u64>;                  // None: undefined
    fn sys_write(&mut self, vcpu: &mut Vcpu, r: SysReg, v: u64) -> Option<Next>;
    fn maintain(&mut self, vcpu: &mut Vcpu, word: u32, v: u64) -> Next;                 // tlbi, ic, dc, at
    fn synchronize(&mut self, vcpu: &mut Vcpu, word: u32) -> Next;                      // dsb, isb
    fn wait(&mut self, vcpu: &mut Vcpu, word: u32) -> Next;                             // wfi, wfe, sev, yield
    fn interrupted(&mut self, vcpu: &mut Vcpu) -> Next;
    fn call_others(&mut self);                                                          // every other vCPU leaves translated code; does not wait for it
}
pub enum Undone { Fault(Access), Unaligned(Access), Unknown }                           // why an instruction was not done by hand
pub struct CodePage { pub words: usize, pub frame: u64, pub space: SpaceId }            // words: 4096, or 1024 for a 4 KiB page
```

- **While the host is asked, the vCPU is out of translated code** and holds nothing of the cache, but in `data_fault`, `Exception::Unaligned`, `sys_read`, `sys_write`, `read`, `write` and
  `exchange`, which can go on where they were in the unit. In those it must not call `Cache::quiet` and then say `Resume` or `ByHand`. So a `dsb` may call
  `Cache::quiet` for its own vCPU, then wait for the others.
- **`code_page` is asked only for code that translated code would not find either.** After a stub, a fault or an interrupt the runtime calls `quiet` if anything was dropped, then looks in the vCPU's
  current lookup table, and enters what is there. So a host that changes what an address means, or may be run, drops it (`Cache::drop_mapping`) or gives another `space`; the walk of the next
  `code_page` alone does not make it so.
- **Nobody waits for a vCPU that was not asked.** When the cache is full, the pages that came first are dropped (`Cache::make_room`), and their memory is free once every vCPU has been `quiet`. One that loops inside a unit never
  is by itself, so the runtime calls `call_others` first. An interrupt that arrives as `Left::Interrupted` is enough: the runtime of the other then calls `quiet` before it goes on. The host remembers
  one that comes while the vCPU is outside translated code, and lets the next `enter` end with it at once. Whoever waits, in the runtime or in a host's `dsb`, calls its own `quiet` again and again
  meanwhile, so that waits don't add up, or go in a circle. A vCPU that sleeps in the host is `away`.
- **`enter` may do `Svc` and `Eret` by itself** and stay in translated code, as `exception` and the runtime would: at both stubs every register is where the plan has it, and NZCV is saved. Code of the
  other level may be entered if `Private::ready` has its `Ctx` as it is now, with the fields for floating point, and `returns` is not 0: then the level's lookup table is current and nothing in it or on that return
  stack was dropped before the vCPU was last let go. The host keeps the `rsp` of the level it leaves in that one's `returns`. Where there is no code yet, `enter` ends at the new level with
  `Left::Stub(Lookup)`, the ARM address in `rax`, and that level's `rsp`, or 0 if it is not ready. An interrupt that comes meanwhile must still end `enter` before a unit runs on.
- **FPCR and FPSR are the units' and the runtime's**, as `Cpu` and MXCSR hold them: a host is not asked. xlate's units read both and write FPSR; a write that changes FPCR is the runtime's. FPCR.FZ, FPCR.DN and "FZ16 or AHP" are bits of `Ctx`, which the runtime adds to `Private::ctx`; the
  rounding is in MXCSR alone. After a write that changes one of them the vCPU goes on in another unit, with an empty return stack.
- **Accesses by hand.** Some must not be done by the unit: those to a device, and those of EL1 to a page of the low half with AP[1] = 0 once units do `LDTR` there (section 8). Neither is in the CPU's tables then, so both
  arrive as `data_fault`, and the host answers `ByHand`. The runtime then has `Translate::access(0, ...)` do the whole ARM instruction of that row, and goes on at the next row, with the flags
  where that one expects them. **Each element is one call of `read` or `write`**, of 1, 2, 4 or 8 bytes, in the architecture's order: a 4-byte LDR is one read of 4 bytes, an LDP of W registers two
  calls. 16 bytes at a multiple of 16, of LDP, STP and Q registers, are one call, which a device sees as two of 8; at other addresses they are two calls. In memory, a call whose bytes lie inside
  16 aligned ones is one step for the other vCPUs (rule 9). A prefetch is none.
  If a call fails, no register has changed, and `data_fault` is asked again, with the first address that failed and `pc` still at the instruction. `Resume` and `ByHand` then mean the same:
  all of it once more, by hand. What it had accessed until then stays accessed, as ARM allows: an access that lies half on a device's page and fails on the other half may reach the device twice.
  An instruction that nobody can do by hand is `Exception::Undefined`, and one that ARM wants aligned is `Exception::Unaligned`; both before any access.
  Every load and store that has code in units can be done by hand, and so can LDTR and STTR at EL1, for which a unit calls `Mem(0)`. So **`read`, `write` and `exchange` have the rights of the
  instruction at `pc`**, as `data_fault` has: LDTR and STTR go as EL0.
  **What this asks of a unit**: an instruction that accesses guest memory is not in code that lies apart from its row, and is the first of its row, if that is a group.
- **Atomics by hand** are `exchange` alone: CAS and STXR one call, the others one after the other until the value they were computed from is there. `bytes` is 1, 2, 4, 8 or 16. For 16, `va` is a
  multiple of 16; for fewer, all of them lie inside 16 aligned ones: for any other address the caller has said `Unaligned` before. It needs the right to write, also where memory holds
  something else than `old`, so that a compare that fails faults like a store. Where there is no such step, as on a device, it is `Unknown`, which nothing was done for.
- **`sys_write` may change what the unit was made for.** If the vCPU's `Ctx` or space is another one after `Resume`, it goes on at the next instruction through a lookup. If not, it stays in the unit, with
  the ARM registers that `Vcpu` then has, as SP may be another one. `MSR` of an immediate comes with a `SysReg` of the word's bits 20 to 5, so with the immediate in CRm, and no value.
- **What EL1's units do themselves**: the registers that are a word (`el1::plain`, which also has the bits whose change is the host's), CurrentEL, SP_EL0, SPSel, DAIF, DIT, PAN, SSBS, and UAO but to set it; and CNTV_CTL_EL0 to read it, where its ISTATUS is known (the timer is off, or its line is high already). Units of EL0 have DIT in `Cpu.dit`. A DC by address,
  other than ZVA, reads a byte there: nothing is to be done about the line, but the address may fault, for which the host finds the DC at `pc`. A write of DAIF that leaves I or F clear asks the
  host if `Private.pending` has `el1::LOOK`, and is the unit's own otherwise. So a host sets that bit before the vCPU goes on in translated code, whenever an interrupt may be waiting, masked or not.
- **The runtime needs no operands of stubs.** It takes the ARM word from the unit: those of `Svc` are for a host that does it by itself, and `SysRead` and `SysWrite` have only the value, in `rax`.
- **A stub other than `Lookup` and `Link` is called from inside its instruction's row**, before that instruction has changed any ARM register. `SysRead`, `SysWrite`, `Op` and `Mem` go on behind
  the call, which counts as their first change (rule 2); `Op` and `Mem` leave their results in the ARM registers, in the row's map, and flags in `Cpu.flags`. After all others the vCPU goes on at the next instruction, through a lookup.
- **The host sets `rbp`** in `enter`, as the vCPU has one address for each ring (rule 11). The runtime leaves it alone.
- An interrupt inside an instruction that must not be started again (rule 2) is taken after it: the runtime sets the trap flag in `Frame.eflags` and enters again.
- **The trap flag is good for one entry**, and clear in every frame that comes back. The entry ends as `Interrupted` after one host instruction, or as `Fault` or `Stub` if that instruction
  faults or goes to a stub. The stub's own code is never stepped: a host whose trap arrives there clears the flag and lets it finish.
- **A fault without an address.** x86 tells none (#GP) for an address that is not canonical, and for one that is not aligned for `cmpxchg16b` or `vmovdqa`. ARM needs it for FAR_EL1, so the
  runtime asks the translator what the ARM word accesses with the registers from before it (`Translate::reach`). If part of that is not canonical, it is a `data_fault` at the first such address;
  if not, it is `Exception::Unaligned`. So a unit uses an instruction that needs alignment only where ARM does too, or behind a test.
- **An address with a tag** (TCR_EL1.TBI0) is such a one. `data_fault` gets it as it is, tag and all, as FAR_EL1 does. If the page is there the host says `Resume`, and the runtime has the instruction
  done by hand, so `read`, `write` and `exchange` take tags too. The second time at the same word the unit is dropped (`Cache::met_tag`), and the next one takes the tag out;
  the translation file is told that its units of that word are outdated (`Kept::outdate`), and gets the new ones. An access of that one that
  fails is a `data_fault` at the address with its tag. The high half has no tags in macOS (TBI1 is 0); where it has, each access is done by hand.
- **A fault with an address is ARM's, not x86's**: the runtime asks `reach` there too. An atomic faults as a write even where x86 only reads first, and an address below the one ARM has
  (DC ZVA with an address inside its block) becomes that one, and one whose tag the unit took out has it again. What is left to the host is ESR's WnR for an atomic: 0 if the page does not let it read either, else 1. Unaligned atomics arrive with
  `write` false, as ARM has it.
- **Exclusives.** LDXR notes its address and what it read in `Cpu.excl_addr` and `excl_val`; STXR is a compare-and-exchange with that value, and then closes the monitor (`excl_addr` = `u64::MAX`), as
  CLREX does. So no store of another vCPU needs to know of a monitor. If others change the value and change it back in between, STXR succeeds, where ARM's would fail. What a host does for it:
  - **ERET sets `excl_addr` to `u64::MAX`**, as ARM's clears the monitor. Without it a thread that comes back between its LDXR and its STXR could succeed by the value that another thread read.
    Taking an exception or an interrupt changes nothing, and neither does an interrupt that the guest does not see.
  - **WFE returns soon by itself.** ARM wakes it when another CPU writes to the address of the last LDXR, and kernels wait for a lock that way. Here nothing tells:
    the monitor compares what is at `excl_addr` with `excl_val` until it differs, a vCPU does SEV or a microsecond is over. Then it lets another vCPU run that has no CPU.
- **Floating-point exceptions (#XM) are how x86 says that ARM's answer is another one.** MXCSR leaves unmasked what leads there: an invalid operation, as the NaN it makes differs in sign and the
  one it takes over may be the other operand's; and with FPCR.FZ set also denormal operands, underflow and a division by zero, so x86's own modes for denormal numbers stay off. The CPU does
  not do such an instruction, and the host says `Left::Float` with `rip` at it. The runtime then has `Translate::operate(0, ...)` do the ARM instruction of that row, forgets MXCSR's flags for
  what is not masked, and goes on at the next row, with the flags where that one expects them. So ordinary numbers cost no check, and EFLAGS stay.
  **What this asks of a host**: CR4.OSXMMEXCPT set, or `SIGFPE` taken; nothing else, as the frame has `mxcsr`. Ring 0 code raises #XM as well as ring 3's.
  **What it asks of a unit**: an instruction that may raise one is not in code that lies apart from its row, and comes before any change of an ARM register.
  `Runtime::float_traps` counts them, each a few hundred nanoseconds. One kind is common enough to be tested for instead: a number that no integer of the size is near enough to, which
  JavaScript engines convert to see if it is an integer. The translator does that off the main way. Not for vectors: a start of macOS has fewer
  than a hundred thousand of both, and the test costs half as much again as the conversion. Another kind in a hot loop would need units that mask invalid operations and test each result.
- The first form leaves translated code for each stub, saving every register. Shorter ways for the frequent ones come once they are measured.

## 7. Code cache (`cache`)

```rust
pub struct Key { pub frame: u64, pub va_page: u64, pub ctx: Ctx, pub space: SpaceId }   // SpaceId::GLOBAL for the kernel, SpaceId::region(n) for what programs share
pub const fn frame(at: u64, words: usize) -> u64;       // `Key::frame`: which page of ARM memory, and of which size. All that takes a frame takes this
impl Cache {
    pub fn now(&self) -> Moment;                                             // taken before the walk and the copy of the page (rule 6)
    pub fn find(&self, k: &Key, word: u32, since: Moment) -> Option<Found>;  // the unit and the host address; `None` if the page was put to sleep after `since`, or waits for `compare`
    pub fn compare(&self, frame: u64, since: Moment, words: &[u32]) -> bool; // false: there was no reason to. After an `ic`, with a copy taken since then: `find` finds again what was made from the same words
    pub fn place(&self, k: Key, since: Moment, words: &[u32], digest: Option<PageDigest>, u: &Unit, at: &dyn Addresses) -> Result<(UnitId, u64), PlaceError>;   // the unit, and the address of its first byte
    pub fn link(&self, exit: ExitId, to: Found) -> bool;                     // checked under the lock: false if either is gone, or rule 4 forbids it
    /// Where an exit goes, and the code there if its page is awake: linked, without a walk. And the same for an address that was in neither table, entered there. `may` is `Parts::has`.
    /// Where vCPUs went lately they find without the lock, and only link or enter it if they can have the lock at once.
    pub unsafe fn follow(&self, exit: ExitId, may: impl Fn(u64) -> bool) -> Option<(u64, Option<Found>)>;
    pub unsafe fn follow_in(&self, t: [Table; 2], pc: u64, may: impl Fn(u64) -> bool) -> Option<Found>;
    /// From then on vCPU `cpu` uses no other table of this level, but for those of regions and of the kernel: a drop clears these and the tables in use, and the others when a vCPU asks for them again.
    pub fn table(&self, cpu: usize, space: SpaceId, ctx: Ctx) -> Option<Table>;   // address and mask for `lookup`; made when first asked for; GLOBAL's and a region's take only units of their own
    pub fn tables(&self, cpu: usize, space: SpaceId, ctx: Ctx) -> Option<[Table; 2]>;   // for the space's own units, and for those it shares: `space.shared()`, its region or GLOBAL
    /// The row at a host address, and all of the ARM state's places there; the next row, where an instruction's code ends. They take no lock: a vCPU asks
    /// at every stub and fault, about the unit it left, whose memory rule 5 keeps until it is quiet. Whoever asks for another address must know as much.
    pub unsafe fn origin(&self, host: u64) -> Option<Origin>;
    pub unsafe fn behind(&self, o: &Origin) -> Option<Origin>;
    pub fn met_tag(&self, o: &Origin) -> bool;                               // an access was done by hand for its tag; true: its unit is dropped, and others are to take the tag out
    pub fn tagged(&self, frame: u64, to: &mut Vec<u16>);                     // the words of a frame for which that is so, until its bytes change: for `translate`
    pub fn look_up(&self, t: Table, pc: u64) -> Option<u64>;                 // the host address that translated code would find in the table; takes no lock
    pub fn enter(&self, t: Table, pc: u64, to: Found) -> bool;               // writes an `Entry`; checked in the same way, as a drop can come between `find` and here
    pub fn enter_shared(&self, t: [Table; 2], pc: u64) -> bool;              // writes what the second of `tables` has for the address into the first too
    pub fn drop_frame(&self, frame: u64) -> Moment;                          // the bytes may have changed: IC
    pub fn drop_frames(&self, frames: RangeInclusive<u64>) -> Moment;        // the same for all that begin in a range
    /// `ic iallu`: has every page copied before it copied again, as if every frame had been dropped, then drops the units whose words differ from
    /// memory, a few at each taking of the lock.
    pub fn drop_changed(&self, read: impl FnMut(&Key, u32, &mut [u32]) -> bool) -> Moment;
    pub fn drop_mapping(&self, spaces: Option<RangeInclusive<SpaceId>>, va: RangeInclusive<u64>) -> Moment;    // the address means something else now, in every space or these and the global one, but in a region only if `spaces` is that: TLBI
    pub fn drop_spaces(&self, spaces: RangeInclusive<SpaceId>) -> Moment;    // the spaces' addresses mean something else now: their own units
    pub fn drop_tables(&self) -> Moment;                                     // an eighth of the lookup tables, those asked for longest ago, when there is no room for one more
    pub fn tally(&self) -> Tally;                                            // how full it is, and why units have gone
    /// No room, in the code area or in the bytes that the cache may take from the allocator for what it keeps about units (`Cache::taking`): drops an
    /// eighth of it, with what still waits to be freed. The pages that have been asleep for longest go first, then those awake for longest.
    /// Nothing they were made from has changed, so it overtakes no translation.
    pub fn make_room(&self, ctx: Ctx) -> Moment;
    pub fn give_back(&self) -> Moment;                                       // the same of the bytes alone, though there is room: when the host's memory is short
    pub fn quiet(&self, cpu: usize);                                         // this vCPU runs no translated code now, and its return stacks are empty
                                                                             // from here on it uses no address, Found or ExitId from before
    pub fn tables_dropped(&self) -> u64;                                     // after a `quiet`: a Table asked for since this was the same number is still good
    pub fn away(&self, cpu: usize);                                          // the same, and it runs none until its next `quiet`
    pub fn moment(&self) -> Moment;                                          // now, for whoever has taken back a flag of another vCPU: once this has passed, nobody goes on by it
    pub fn passed(&self, m: Moment) -> bool;                                 // every vCPU has been quiet since: the `dsb` may return
    pub fn is_behind(&self, cpu: usize, m: Moment) -> bool;                  // this one has not
    pub fn waiting_by(self, pause: fn()) -> Cache;                           // `pause` is called at every turn of a wait for the lock
    pub fn pause(&self);                                                     // and here, by whoever waits for others in a loop of its own
    pub fn find_host(&self, host: u64) -> Option<(UnitId, Row)>;             // for any address, under the lock; also in a dropped unit, until its memory is used again
}
```

**A region's unit is entered from elsewhere by a gate** for the entry: `cmp byte [rbp + the flag of its part], 0; jne entry; mov rax, pc; jmp Walk`. `enter` and `link` make it when the first comes to that entry, in lines of the code area apart from units, two to a line, and it goes
with the unit. Lookup tables and links hold the gate, all but the links from one unit of a region to another of the same part: whoever is in the one may be in the other. `Found.host` is the entry itself, for a vCPU whose way there has just been looked at.
So a program's own code, and every jump in it, is as if there were no regions, and only who comes from elsewhere pays for the test. A gate changes `rax` and the flags, which mean nothing where a unit is entered.

Each address space and context has a lookup table (`Entry`), and each region, like the kernel, one for its units. In EL0 `lookup` is the program's own and `second` that of the vCPU's region (rule 10), so a new program starts with every address of the
libraries that is known, and both change where the space does. A program's own unit looks into `lookup`. If it finds nothing it asks, and what `second` has is written into `lookup` as well, its gate as always: so the program's table has those of the
region's units that its own code comes to. A unit of the region looks into `second` (`Reloc::Region`), and the host then into `lookup`.
The tables of regions and of the kernel have 65,536 entries, as all programs' libraries are in one, and those of programs 4,096.
In EL1 translated code looks into `lookup`, and the stub then into `second`. The first is the kernel's, with `GLOBAL` as its space. So is the second until EL1 runs a unit that is its space's own: then the vCPU goes on with the table of that space there,
until it next lets go. With the MMU off, `space` is `FLAT`, and nothing is shared: an address means itself there.
**No vCPU finds a dropped unit in a table, a region's in a program's neither**, whatever the flags say, as a gate only knows whether the part is the region's, not whether its own unit is still there. So a drop takes the unit out of the table of its own space
and out of those that vCPUs use, and a program that comes back later has its table cleared of the rest first (`Cache::table`).
**A page of 4 KiB and one of 16 KiB that begin at the same place are two frames.** Kernels with 4 KiB pages say of 16 of them or of a block that they are one mapping, and later split it. What was made of the large page goes on behind the small one's end,
where another page may be then. So a host names a frame by its address and its size (`cache::frame`), and after an `ic` it drops both.
**A TLBI or an `ic` drops no unit, it puts its page to sleep**: the links from other pages, the table entries and every `Found` of it are cut, and the vCPUs let go of it, as if it were dropped. After a TLBI
a walk that finds the same frame at the same address finds the units again. After an `ic` the first to come there compares the words that each was made from with a new copy of the page, for all
that was made from the frame, and those that differ are dropped. So a host that puts other bytes in a frame says so with `drop_frames`: `drop_mapping` alone is for an address that means another frame. Kernels do both far more often than code changes: Linux with each fork, and macOS with `ic ivau` for each page of code it brings in.
**A space takes over what sleeps in another.** A program that ends leaves its code asleep, and the next process with the same program would make all of it anew. So `find` gives a space that has nothing of a frame a page of it
that is asleep elsewhere, in the same context, once every vCPU has been quiet since it fell asleep. The page gets the new key, for its new address too: then each `Reloc::GuestPc` in the code goes up by the difference. Links inside
the page stay, and those that lead out of it go back to their stubs, unless the page is at the same address and they lead to what the new space has as well (GLOBAL's, or its region's). The page is still asleep then, and `find` asks of it what it asks of each: a walk
begun after every drop of the new key, and bytes that nobody has said to have changed. Units of a region, of GLOBAL and of `FLAT` are neither given nor taken. Nothing leads to the page by its old key any more:

| What knew it | Why nobody follows it |
|---|---|
| Lookup tables, links from other pages, a `Found` or an `ExitId` somebody holds, return stacks | Gone since it fell asleep, or not used after a `quiet` |
| Lists of pages to drop for an address or a space | A page that is asleep is in none; it comes in by its new key as it wakes |
| The drop that waits for it to be left, by the old key | It has passed, so whoever finds it waits for nothing |
| The space it was of, which comes back to the page | It finds nothing, as after making room, or something else that is asleep. It has the page whole or not at all, as a page changes hands under the lock |
| Marks of a frame: changed bytes, digests, words that met tags; `Kept`'s | They go by frame and digest, and are the same for all |

**Of the words that a unit was made from, the cache keeps their SHA-256 digest** and compares that. `Origin.instruction` is there only for what the CPU or a stub may leave the unit for: loads, stores, system and
floating-point instructions, and any with a `Reloc::Stub` in its row; `None` for other arithmetic and branches. A host that shows code reads the memory for those.
Dropping spaces takes no table away. The entries of its units go with them, and those that are left lead to global units, which a TLBI of an ASID leaves alone on ARM too.

**Two addresses, two areas.** The cache writes code and tables through an address of its own and hands out another, where both rings can only read (and run) them. EL0's and EL1's
code are in separate areas, as SMEP keeps ring 0 from running ring 3's pages. No link crosses from one to the other. Units are placed at multiples of 64.

**The translation file** (`cache::store`) keeps translated code across starts. There is one for each VM, beside macOS's disk, and macOS never sees it: it is no device of the ARM
machine. It fills by itself with what is translated while the VM runs, and the careful compiler writes into the same file later. It only grows, by batches, each written whole at a
multiple of 4096:

| Part | Contents |
|---|---|
| Header | Magic with the form's version, the identity (translator version, plan id, host features, guest feature set), length, number of records, a 64-bit sum of these and the index |
| Index | For each record: a 64-bit hash of the 16 KiB ARM page, its context, its length, a sum of itself, its place in the batch and the identity |
| Records | One after the other: the units made from a page in a context, each behind its length and the words it was made from, unpatched, little-endian, no pointers |

- **A start reads the indexes alone.** A page is looked up by its hash (`PageDigest`) when it is first run, and only then are its records read and their sums checked, once in a run. A sum finds what disks and machines that stop do: zeros, an end that is missing, bytes of an earlier file or of another record. It is no help against somebody who writes to the file on purpose, who can write to the machine's disk as well.
- **A unit is unpacked and placed when code goes there**, in each address space by itself, unless one is asleep that can be taken over. A new process wants a few of a page's units: to place all cost as much time as to translate those few.
- **What was read, and what is translated in this run, stays at hand**, what was asked for longest ago going first, so the next process with the same page, or a page that comes back after it had to make room, has it from there.
- **The hash only says where to look.** A unit is used if the words it was made from are the ones the page has now, compared one by one. So two pages with the same hash, and a hash taken a little too early, cost time and no more.
- **Every part is copied first, then checked, and only the copy is used**, as the file may turn into zeros between two reads (section 8).
- **A unit is good at every address.** So `Translate::translate` is not told the page's address: what needs it has a `Reloc::GuestPc`.
- **What is torn, damaged or of another identity counts as not translated yet.** So a crash costs the last batches and never correctness, an empty file is a good one, and neither a
  macOS update nor another CPU needs the file cleared. Whoever appends goes to the next multiple of 4096 first, so that what follows a torn batch is found.
- **Code runs from the cache's memory, never from the file.**
- `cache::store::Kept` is the file while a machine runs, shared by all vCPUs. `Runtime::keeping` has the loop ask it for a unit that can be entered at a word before it translates, and hand it each new one. The file
  gets up to four units for a word, each made from other words of the page: a digest can be from before a write that is not followed by an `IC` yet. A host gives it two small traits: `File` (`size`, `read` into a copy) and `Sink` (`ready`: the batch before is done with; `append`). A batch leaves at 1 MiB, and
  with `Kept::save` when the machine ends. While the host is not ready the rest waits.
  Of several units for a word, the last one in the file is asked first, and those that `Kept::outdate` names are not asked again in this run.
- **What is kept in memory is bounded**, each part as `Kept::open` is told (`Room`): the units at hand, those that wait for the host, which ones this run has added, and the file's index. What comes past that is
  not kept, nor is anything while `Sink::room` says that memory is short. The runtime asks before it makes a unit (`Kept::has_room`), as no request for one can be refused: `xlate::MOST_BYTES` are what it takes at
  most. If memory is short, the units at hand go, and then an eighth of what the cache notes (`Cache::give_back`). No batch or record needs much more than 1 MiB in one piece. The monitor's shares are in its module `shares`.
- **A unit may be in the file more than once.** Which ones a run has added is forgotten for the pages asked for longest ago, once that is too much. One of them that is made again is added again: so the file grows by
  no more than what is made again, and it has its limit. A start takes one of those that are the same.
- **A file whose index does not fit in memory serves as far as that goes, and gets nothing more**, or the rest would be added at every start.
- **Without a file the units at hand are all there is.** The monitor has them always: a program that starts again, mostly at another address, takes its code from there.
- **It is made on the user's own computer and never leaves it**, as it holds Apple's code in translated form: not shipped, uploaded or put in a report. Deleting the VM deletes it. Deleting
  the file alone costs only time.

## 8. Monitor, VM and QEMU (`mmu`, `gic`, `abi`)

**Rings and permissions.** EL0 is ring 3, EL1 is ring 0, in one set of x86 tables per address space, both halves in it. ARM's four access forms are x86's U and W bits exactly.
Execute permission is checked when code is looked up: guest pages are never executable in the x86 tables.

With the ARM MMU on, **a page of the low half with AP[1] = 0** (the kernel's own, or execute-only for programs) is a supervisor page of the x86 tables, but **never in tables in which units do `LDTR`
and `STTR`**: ring 0 would reach it, and so a kernel copy from user memory could read what the program itself may not. So a vCPU's tables of one address space are open or closed:
- They start open. Such pages are mapped like any other, and `Private.low_end` is 0, by which every `LDTR` and `STTR` goes by hand. Firmware, and a kernel that runs in the low half, stay there.
- The first `LDTR` or `STTR` of the low half that is done by hand closes them, for as long as they exist: the monitor takes out what they have of the low half, if any such page is there, and
  `low_end` is 2^47 from then on. An EL1 access to such a page faults now, and the monitor does it through its own walk.
- `low_end` goes with the tables in use: the host sets it at every entry into units. The tables are this vCPU's alone, and it writes them outside of units, so nobody else is told.

**PAN is SMAP**, and no part of `Ctx`: plain loads and stores are the same code either way.
- `Private.pan` is the truth and AC follows it, but for the stretches below. Every entry into EL1 code sets AC if the field is 0. It also does if the vCPU goes on **where it was**, in the same unit
  after a fault, an interrupt or a stub, and had AC set there (`Frame::OPEN`). Whoever goes on anywhere else, or has written a system register, starts from the field alone.
- An exception to EL1 saves the field into SPSR, then sets it and clears AC when SCTLR_EL1.SPAN is 0. ERET sets both from SPSR.
- `MSR PAN` is an inline `stac` or `clac` and one store to the field.
- **`LDTR` and `STTR` at EL1 have EL0's rights without a walk**: a page of the low half that closed tables have is one that EL0 may read, and AP[2] forbids a write to both levels or to none. So a unit
  does the access with AC set, once it has compared the address with `Private.low_end`, unsigned. An address from there on, and so any of the high half, goes to `Mem(0)`, by hand and with the rights of
  the instruction at `pc`.
- **AC stays set from one of them to the next**: `stac` and `clac` take some 40 cycles together, more than the 64 bytes that a round of a kernel's copy moves. A stretch goes over plain loads and
  stores, arithmetic and branches in the unit, also round a loop, and ends before anything else and at every way out: the field is loaded into `rcx`, and `clac` done unless it is 0 (`jrcxz`). Both ends
  have rows of their own. **PAN holds inside**: a plain access first tests that its address is in the high half, and is done by hand if not, where the host sees to PAN.
- **One test does for what follows it** in the stretch: an access by the same base, from the tested address up to 4 KiB on, as the hole between the halves is larger. The high half has no such hole behind
  it, so there the test fails in the last 4 KiB too. Code behind a test counts on it, so a vCPU whose access failed one goes on through a lookup.
- **A write of TTBR0_EL1 or TTBR1_EL1 may be noted and done later.** Linux writes three for one switch between programs, with an empty table in the middle, and each would cost a way out and
  a CR3. With PAN set, EL1 reaches no page of the low half that programs may reach too. So while the tables in use have no other there, no mapping of the high half is for one ASID
  alone, and EL1 runs only code that all spaces share, the host sets `Private.may_switch`. Such a unit then stores the register and `Private.switched`, and goes on with the CPU's tables of before.
  **Whatever could reach the low half asks the host first**: `low_end` is 0 from the write on, so each `LDTR` and `STTR` goes by hand; `MSR PAN, #0` and the short way of `ERET` leave if `switched` is set;
  everything else is a fault or a stub. The host changes the tables as soon as `enter` is over, before it does anything else. In the high half nothing has to wait for that: what is mapped there stays until
  a TLBI anyway, and what is not is a fault. The unit writes the register first and `switched` right behind it, so that the host never sees to half of a write that an interrupt stopped.
- Units never write EFLAGS as a whole, so no `popf`: it would carry AC, IF and TF. `sahf` is fine.
- CR0.AM stays 0, as AC in ring 3 would otherwise mean alignment faults.

**Addresses.** Both halves are 47 bits. The ARM system may give its low half 48, as Linux does for its map of physical addresses while it starts: what is mapped from 2^47 up is done by hand. The monitor and all translated code live in one top-level slot (512 GiB) of the high half, chosen where the guest's kernel has none, and
position-independent. A guest kernel with more than 47 bits is refused (build test Linux with 16 KiB pages and 47 bits, or 4 KiB and 39).

**Pages.** Leaf sizes: 16 KiB as four 4 KiB entries written together, a 2 MiB contiguous run or a 32 MiB block as 2 MiB pages.
Each vCPU has x86 tables of its own, a set for each address space (`Key`: the ASID and the low half's table) it ran lately, with one high half for all of its sets.
- **All pages of the high half are global in x86.** Those that ARM calls private go before another ASID is entered. Pages of the low half that ARM calls global are not global in x86: another
  set may hold them, and only the set in use is looked at when one goes.
- A process switch loads CR3; where the CPU has PCID it keeps entries, and the design needs none.
- What a set misses of the `TLBI`s while it is not in use it reads from their log when it is used again. If the log has moved on too far, it starts empty.
- **A `TLBI` for one vCPU** drops what ARM's tables no longer say, and leaves the rest: an ARM CPU may walk them again right behind it. The set in use is compared at once, the others when they are used
  again. macOS does one over the whole shared region at most switches between programs, and as a rule nothing has changed.

```rust
pub trait Tables { fn read(&self, pa: u64) -> Option<u64>; }                     // ARM page-table words
pub fn walk<T: Tables>(t: &T, r: &Regime, va: u64, user: bool) -> Result<Leaf, Fault>;    // `Leaf::check` says whether an access is allowed
impl Walker<'_, T> { pub fn walk(&mut self, va: u64, user: bool) -> Result<Leaf, Fault>; }    // the same for many addresses in order, with one read each
pub trait Hardware: Tables { /* words that all vCPUs see, a full barrier, this vCPU's TLB and CR3, an interrupt for another vCPU */ }
impl Shadow {                                                                    // one vCPU's tables, for that vCPU alone
    pub fn enter(&mut self, h: &H, r: &Regime, key: Key) -> Result<(), Failed>;  // use the tables of an address space
    pub fn fill(&mut self, h: &H, r: &Regime, va: u64, a: Access, user: bool, pan: bool) -> Result<Filled, Failed>;    // after a fault: mapped, to be done by hand, or ARM's fault
    pub fn by_hand<T>(&mut self, h: &H, access: impl FnOnce(&H) -> T) -> T;      // an access by a walk of its own, which a `dsb` waits for
    pub fn low_end(&self) -> u64;                                                // for `Private.low_end`
    pub fn close(&mut self, h: &H);                                              // units do `LDTR` and `STTR` here from now on
    pub fn invalidate(&mut self, h: &H, op: Op);                                 // a TLBI for all vCPUs, finished by
    pub fn finish(&mut self, h: &H);                                             // the `dsb`; `unfinished` says whether one has something to wait for
    pub fn finish_alone(&mut self, h: &H) -> bool;                               // the same if nobody has to be waited for: whether it is done
    pub fn invalidate_here(&mut self, h: &H, r: &Regime, op: Op);                // a TLBI for this vCPU, done at once
    pub fn drop_all(&mut self, h: &H);                                           // TCR, MAIR or SCTLR changed
    pub fn answer(&mut self, h: &H);                                             // what another vCPU's request asks for; right at any other time too
    pub fn sleep(&mut self, h: &H); pub fn wake(&mut self, h: &H);               // in between nobody waits for this vCPU
}
pub fn tlbi(crm: u16, op2: u16, value: u64, r: &Regime) -> Option<(Op, bool)>;   // what a TLBI drops, and whether on all vCPUs
```

**`abi`.** `crates/abi/src/lib.rs` is the reference: the machine's memory layout, the state each vCPU starts in, `Boot`, `Shared`, and the calls. In short:
- The monitor is a flat file. The VMM puts it, its heap, the code cache, `Boot` and `Shared` below 4 GiB, and starts all vCPUs at once in 64-bit mode, on page tables that map everything at its own address.
- **ARM physical addresses below 4 GiB are placed elsewhere** (`Boot::guest_physical`), since the x86 APIC pages would fall into the ARM machine's PCI window.
- **Device access: the monitor does one plain `mov` of 1 to 8 bytes at the device's guest-physical address**, which leaves the VM as an ordinary MMIO exit. Doorbells with an `ioeventfd` then work
  as they do for x86-64 guests. What the guest maps as ARM device memory always goes this way; what it maps as normal memory is mapped, whatever is behind it.
- The GIC, the timers and PSCI are in the monitor. The VMM only moves SPI lines: `level`, then `raised` for a rise, then an interrupt on one vCPU. So a pulse is not lost.
  A fall is told in the same way, or the guest takes an interrupt again and again that is over. It needs no interrupt of its own while `raised` still has a bit in that word, as the monitor then has yet to look.
- The guest's memory is one span, `Boot.ram`, and from version 3 on a second one for firmware that has memory of its own, `Boot.firmware`. Only there does the monitor fetch code and read page
  tables, and with the MMU off all else counts as devices.
- `out` to port 0x5e00 asks the VMM: off, reset, crash, log, parked, ready, and from version 2 on, save.
- **The translation file** (section 7), version 2: the VMM maps it read-only behind the ARM machine's first 4 GiB, as it is at the start: `Boot.store`. Length 0 is a new file, address 0 is none.
  To save, the monitor fills a buffer of its own, puts its place and length in `Shared` and calls save. The VMM appends it on a thread of its own, at the next multiple of 4096, and counts
  `Shared.saved` up when it is done with it, written or not, so no vCPU waits. A full disk is logged once and ends the saving, and the VM runs on. A clean exit finishes the batch in hand and
  flushes the file. At its size limit nothing more is appended,
  and one that is nearly there at a start begins anew as an empty file: what fills it may be other builds' code. run-vm's limit is 1 GiB.
- **The registers for a debugger**, version 3: ARM's own view of them, `Registers`, is in the monitor's memory at `Shared.registers_at`, one after the other. The monitor's `Vcpu` is no part of the
  contract. To look, once `registers_at` is there, the VMM sets `Shared.park` to 1 and sends every vCPU the interrupt. Each stops between two ARM instructions, writes its `Registers` and calls parked, which returns once
  `park` is 0. A vCPU that sleeps does so too, and one that is switched off, which says just that. Before the call it lets go of the page tables and the code cache, so a vCPU that waits for
  others in a `dsb` gets on and can stop as well. What the VMM writes there changes nothing.
- **Where the disk fails to give a page of that file, the whole file reads as zeros from then on**, the saving ends, and the VM runs on without it. That can come between two reads of one byte. So
  the monitor copies a record first, then checks the copy and uses nothing but the copy.
- **The guest's identity registers are the monitor's own**, as only the translator knows what it can do. The VMM gives the address width.

**QEMU side.** A new accelerator for `qemu-system-aarch64` on x86-64 hosts, as HVF is one on Macs: the `vmapple` machine, its devices and the ARM CPU object stay; the accelerator's
CPU thread runs an x86 vCPU instead. It owns the KVM (later Hyper-V) calls, the memory slots, a GIC class that writes `level` and `raised`, and the copy of `Registers` into QEMU's ARM state.

## 9. Rules that keep it correct

1. **Exact state.** At every host instruction that can fault, all ARM registers hold their values from before the ARM instruction, in the places the side table names. So inside one ARM
   instruction: first all memory accesses, then destination, write-back and flags. A fault means "not executed"; of a faulting store pair, one half may have been written, as ARM allows.
2. **Interrupts** may arrive at any host byte. `Row.commit` is the first host byte after which the instruction must not be started again: behind its first store, atomic or register
   change. Before it: the state is the instruction's start. After it: single-step to the next row. A fused group counts as one instruction.
   A row whose `commit` is 0 has no such byte at all: its first one is already past the start, so an interrupt is never taken there, and the steps go on to the next row.
   A step goes through `Frame`, which has neither `k1` nor the upper halves of `ymm`: from `commit` on, nothing that is still needed is in one of them.
   After a fault that the host has mended, the row starts again from its first byte unless `commit` is past, for the same reason.
3. **A translation belongs to physical bytes and to a mapping.** It is entered only through a lookup table or a link of the *current* address space, and an entry is written only after a
   walk of that space's tables, with execute permission, under rule 6. One such walk is good for the whole page until a drop puts it to sleep, for every vCPU in that space or, if the page belongs to a region or to
   all, in that one: what is awake there in the same context may be linked and entered without another (`Cache::follow`), but a region's only while the vCPU has the flag of its part, for which it asks as a gate does (rule 10).
   The runtime uses the table as translated code does (`Cache::look_up`), and walks only for what is not there. The return stack is the third way in: rule 5 says when it is emptied.
4. **Links** join two units only when both are in the same space, or the target is global, or of the region that the space is in. A drop cuts every link into a unit and takes it out of the tables that vCPUs use, and out of what `follow` finds, before the moment that it waits for; the other tables are cleared of it before a vCPU uses them again. Only links inside a page that goes to sleep stay, as its units come back together.
   **A link into a region from elsewhere, or from another part of it, goes to the unit's gate** (rule 10), which tests the part's flag at each pass. Inside one part of the region a link is straight.
   Other vCPUs may be running a link while it is written, so only its aligned 4-byte displacement ever changes, in one store, to a unit or back to the stub.
5. **No memory of a dropped unit is reused** until every vCPU has called `quiet` since. The drop asks the others by an interrupt. A vCPU interrupted in translated code **leaves its unit at
   the next row** (rule 2), handles the request, calls `quiet` and is sent on through the lookup table. So a unit that loops inside itself for ever is left as well, and no loop needs a check.
   **What the cache knows of a unit stays as long as its memory**, and is freed in the same step. It changes only as another space takes the unit over, once every vCPU has been quiet since nothing leads there any more. So a vCPU that left a unit may read it without the lock until its own next
   `quiet` (`Cache::origin`, `Cache::behind`): before that the unit's place cannot be another's, whoever dropped it.
   **The return stack holds host addresses**, so a vCPU empties both of its own before each `quiet`: it points them at a sentinel pair that matches no
   ARM address, and a return there goes to `Lookup`. When the space changes, it empties EL0's, and of EL1's the entries for the low half.
   EL0 and EL1 have a stack each, not two addresses of one: ring 0 never returns through an address that ring 3 could write.
   Each has an unmapped page at both ends. A push that runs into one is no ARM fault: the monitor empties the stack and repeats the push. So BL and BLR push before they change any ARM
   register, or can be started again.
   **A vCPU that waits for another must not keep a CPU from it.** The host may have put that one off its CPU, as it does whenever it has less CPUs than threads to run, and then a
   waiter that spins does so for milliseconds. KVM tells the monitor who does not run (steal time). The waiter then sleeps for some microseconds at a time, and so does a vCPU that
   has just answered one that does not run. While all run, a waiter spins.
   **The cache's locks** are held with interrupts off and never while waiting for another vCPU, so whoever waits for one waits a bounded time.
6. **A page-table fill can lose a race.** Walk, write the x86 entries, full barrier, walk again, and take them back if the answer is another one. Whoever removes an ARM mapping writes, has a
   full barrier, and then looks into the x86 tables of the others: so the fill sees the removal, or the look sees the entry. An answer that maps nothing, such as a fault, is walked for twice as
   well: no `dsb` waits for a fill's walk, so a table may be given up and used for something else under it.
   **So can a translation**: the code changes after its page was copied, and the `ic` or TLBI finds no unit to drop yet. So `Cache::now` is taken before the walk and the copy, every drop is
   noted, and `place` refuses a unit whose frame or mapping was dropped since. The caller starts again from the walk.
7. **TLBI and `ic` are queued and finished at the `dsb`.** `ISB` has nothing left to do: such a `dsb` leaves the unit, and a write of a register that changes how code runs does, too. The host says which `dsb` that is: `Private.unfinished` is not 0 from a TLBI or an `ic` on, of either level and whatever it dropped, until a `dsb` has finished it, or at once where no other vCPU has to be waited for. Any other `dsb` of EL1 is a locked operation in the unit; EL0 cannot read the field, so all of its leave. The `dsb` returns only when every vCPU that may hold the space has dropped its entries and said so. A vCPU waiting for an answer
   answers others meanwhile.
   **It waits for what was dropped earlier for another reason as well.** A unit or a page-table entry thrown away to make room is gone from the tables, but a vCPU that has not been asked
   since may still be using it. The same holds when two vCPUs drop one page and the second finds the entry gone. A TLBI or `ic` that then finds nothing to drop has not finished until that vCPU has let go. `Cache` counts this in the `Moment` it returns.
   For page tables there is no such case: what a vCPU removes from its tables it removes from its TLB before it goes back to translated code.
   **Two that wait for each other both get on**: whatever else the monitor waits for another vCPU for, it calls `Shadow::answer` on each turn.
   **It waits for accesses the monitor does by hand, too** (devices, rare instructions, kernel-only low pages): one walks ARM's tables and then uses the physical address, with nothing in
   the x86 tables to show for it. So it is announced before the walk and withdrawn after the access, and a `dsb` waits for those announced before its TLBI. `Memory::read` and `Memory::write` do
   that inside, so `Stub::Mem` goes through them alone.
8. **Code changes are seen by `ic`, not by watching writes.** `ic ivau` puts the units of the frame to sleep that the address is on, whatever address it was reached by, until they are compared (section 7). It is the common form: macOS's
   kernel uses it for every page of code it brings in, and `ic iallu` only as a CPU starts. For `ic iallu(is)`, the words each unit was made from are compared with memory, and the units that
   differ are dropped. No dirty bit can stand in for that, as a device's writes set none. CTR_EL0.DIC reads 0, so that programs announce their code; IDC reads 1.
   **One `ic ivau` does for the others of its page** until the next `dsb`. ARM puts an `ic` in no order with stores and other `ic`s but by a `dsb` between them, so the later ones may as well have been done with
   the first; whoever makes units of the page from then on has a copy of it that is no older. A kernel does 64 to 256 in a row. The host notes the page, by its address, in `Private.recalled`, and takes that back at a
   `dsb` and when the page tables become others; units of EL1 leave only for another page.
9. **Order of memory.** Plain loads and stores are plain. LDAR and LDAPR are plain loads. STLR is `xchg`, or a store and a locked operation. DMB ISHLD and ISHST keep the compiler from
   moving accesses and emit nothing. DMB ISH and DSB are a locked operation. **The translator never moves, joins or drops a guest memory access**, except that all that one instruction
   accesses may be one access. Where such a store crosses into a page that faults, nothing is stored, and the instruction starts again. By-hand accesses to devices keep ARM's sizes.
   What leaves the unit keeps the same order: the runtime has a fence of its own at a `dsb`, as `syscall` and `sysret` wait for no store, and an STLR by hand has one before and behind it.
   **16 bytes at once.** The guest is told LSE2 (ID_AA64MMFR2_EL1.AT = 1), as every Mac has it and Apple's Objective-C runtime counts on it for its method caches. An aligned 16-byte
   `vmovdqa` (or `vmovdqu` to an aligned address) is atomic on every Intel and AMD CPU with AVX, by both makers' manuals. So LDP, STP and Q loads and stores use one 16-byte access, but for a base of SP or
   X29, which use two 8-byte moves: no other CPU reads a stack slot pair it was not given by an ordered store. An LDP of two 8-byte registers also uses two where bit 3 of its address is
   set, as ARM promises no more there, and the one access waits some 20 cycles if a half of it was just stored. CASP and 16-byte exclusives are `lock cmpxchg16b`. LSE2 also makes smaller unaligned
   accesses inside 16 bytes atomic. Intel promises that within a cache line. On AMD it is measured on
   Zen 4, not promised: AMD promises it within 8 bytes only. `LITMUS_VARIANTS=200 LITMUS_ROUNDS=3000 cargo nextest run --release -p xlate --test litmus` shows it ("8 bytes at once"), so run that on another CPU before it is trusted.
10. **An address space is its ASID with the first table of its low half.** Our x86 tables, lookup entries and private units are a cache keyed by both: any of them may be thrown away at any time.
    An ARM CPU has a TLB of its own, so without `TTBR.CnP` two vCPUs may use one ASID for different programs at the same time, and one vCPU in turn, with a TLBI for itself alone in between. macOS does both, as
    its kernel for virtual machines has 8 bits of ASID and up to 2048 programs. **A TLBI speaks of ASIDs only, so it is for every space that the ASID has.** Nothing else says that a space has changed hands.
    `SpaceId::own` names a space by the ASID and a number that the monitor gives each of its low tables. A number is given again only after the cache has dropped all of the space, with no vCPU in it: for a TLBI of
    all that the ASID has, or to make room, for the space that was used longest ago. **In EL1 the vCPU stays in the last space of EL0** until EL0 runs again or EL1 comes to code that is not global, so the empty
    tables that kernels load in the middle of a switch are no space. EL0's `Ready` is `NOT` from the write that led elsewhere on, so that an ERET which stays in translated code does not go on with the last program's return stack.
    **Global pages of the low half belong to a region.** macOS maps the libraries of its programs for all ASIDs at once, but some programs have others there, or none. On a switch between two that differ
    it drops these mappings with a TLBI for that vCPU alone, over a hundred times a second, while other vCPUs go on with either. So a region (`SpaceId::region`) is the set of last-level tables that its code
    was found through, one or none for each **part** of 32 MiB, which programs with the same libraries have in common. A vCPU is in one region or in none, which the last bits of its space say (`SpaceId::within`).
    macOS starts each program without any of these tables and enters one after the other, as the program comes to them, and gives many a program a table of its own for one part.
    So the space says only which region's code the vCPU may see. **It may enter a unit of a part only while the part's flag in its `Shown.parts` is set, and that is so only while its own tables lead to the region's there.**
    The flags are each vCPU's own. Every way to a unit of a part from outside it tests the flag: the unit's gate, to which links (rule 4) and all lookup tables lead, and `Parts::has(va)` for whoever would go to its code without the gate and without a walk.
    That is the whole question: a flag is set only when nothing is left to compare for the vCPU. It counts from `Host::space` on, which sets the flags anew where they may be old, until the vCPU next leaves EL0. The monitor (`regions`) sees to them:
    - **Only the vCPU itself sets one**, under the region's lock. Before it runs a program with other tables than before, it does so for all parts at once, one walk for each.
      Later it does it for a part where a walk has found a page of the region's table.
    - A table, or a page of one, is added to the region if it has none for that part. Otherwise the page is the program's own, as one is that is mapped by a block.
    - After a TLBI for itself alone, a vCPU looks at its tables again before it runs a program. The addresses are noted with the part, and whoever sets its flag next, that vCPU at the latest, looks at the entries there. The code of
      those that are others is dropped, and the rest stays, with links and table entries. This costs a read for each page with code there, however many units it has.
    - An entry that was changed, with no TLBI for its page since by any vCPU, may still be used by one that comes, even if that one never had the table. ARM allows that only among CPUs that share their TLB (TTBR.CnP).
      It is so for a program's own pages and the kernel's too, as all vCPUs use the same translated code: [plan.md](plan.md), section 6.
    - **Whoever does a TLBI for all vCPUs, by address, by ASID or of everything, takes back at once the flags of each vCPU** whose tables no longer lead to the region's, in the parts that the TLBI is for. Such a vCPU may be on its way
      through a gate, or in a loop of that part. So the `dsb` waits until each has let go of all code since then, with its return stacks (rule 5), as it does for code that was dropped.
      The code stays, for the others: macOS takes a program's tables apart whenever one ends, and hardly ever has a page of the libraries changed.
    - It also waits until no vCPU runs what the region has dropped, not only what this TLBI had dropped: who drops code after a TLBI for itself alone does not wait for the others.

    **A vCPU's TLBI for itself alone, of an ASID or of all, drops no code either.** Only that vCPU is not to go on with what it had, and macOS 27 does one of all at each switch between programs with other libraries,
    where nothing has changed. So the vCPU looks over the code that can be reached (`Cache::look_over`): for each page, whether its own tables lead to the same frame now, and may run it. It looks at the kernel's code
    during the TLBI, at a program's before it next runs that program, and at a region's as above. What has moved goes to sleep, for all vCPUs, and who is just finding a page by an older walk walks again.
    A vCPU that comes to a program, from another or from other tables, looks it over too, before it runs it. Otherwise it could be given a page that others may keep after a change and it can't have, and nobody would wait for it.
    The other vCPUs are not waited for, as ARM promises nothing of them there. Before, one such TLBI put all code to sleep for all.

    **What is kept over a TLBI needs somebody to vouch for it.** ARM lets a kernel take a table out, do the TLBI, and only then clear the table and use its memory for others. So an entry that still says the same at the
    TLBI proves nothing, unless a vCPU's own tables lead to it at that moment: then the memory is not free yet, and before it is there comes another TLBI.

    | What | Who vouches, and when |
    |---|---|
    | A part whose flag some vCPUs have, at a TLBI for all | The tables of each of them, looked at by whoever does the TLBI. A vCPU whose tables lead elsewhere loses its flag. If one keeps it, the table is still in use, and its entries are compared |
    | A part whose flag nobody has, or has kept, at such a TLBI | Nobody. The addresses are noted with the part, and the first vCPU to set its flag compares the entries there, which its own tables lead to. Both under the lock of the region, so a later TLBI finds that flag |
    | Any part, at a TLBI for one vCPU | Nobody. The addresses are noted in the same way, and that vCPU sets its flags again before it next runs a program. Another that comes earlier compares the entries for it |
    | Any part, at a TLBI by ASID | It is not for global pages, but for what the ASID's tables lead to: the flags are looked at as above, and no entry is compared |
    | A space with no vCPU in it, at a TLBI for all, by address or by ASID | Nobody, and none is needed: its units go to sleep whether anything has changed or not, and only a new walk wakes them |
    | A program's own space, and the kernel's code, at a TLBI for one vCPU of all or of the ASID | That vCPU, and for a program's each one that comes there later: its own tables lead there when it looks. A TLBI of an ASID is not for the kernel's |
    | A region that is emptied, to be used for other tables | It has no vCPU in it, and all its code is dropped under its lock. Who comes back is let in by the tables that it has then |
    | The x86 tables of a program that the vCPU does not run, at a TLBI for that vCPU | Nobody. They are compared before they are used again (`mmu`) |

    **A drop may be overtaken by another.** The cache gives its lock up between two pages, so a second drop of the same may begin, or somebody come back, before the first is done. What the first wrote down at its
    start is then not its own any more. So each mark that is read after the lock was given up says whose it is:

    | Mark | Whose it is, and what if another began meanwhile |
    |---|---|
    | Nobody has used a space's lookup table since a drop of the space, so it may serve another space | The moment of the last drop that began. Only that one gives the table away: an earlier one may be done before the table is empty |
    | A frame's bytes may be others, since some moment | Of every drop of the frame: the moment only goes up |
    | All pages of that frame are asleep, so the next drop need not look | Of the note itself, by its number. A drop says so at its end only if the note is the one it met first. A comparison takes the note away, and pages wake after it |
    | When the last unit that a drop is for was cut or put to sleep, which its `dsb` waits for | Nobody's. It is looked up at the end, over all that has not been freed, whoever dropped it |
    | How much still waits to be freed, when units make room | Nobody's. It is counted for all, so two that make room at once make it once |
    | A space is to be left, and its number free again | A ticket. The last drop that was announced has it, and a vCPU that comes to the space takes it away |
    | A region's members with their flags, its tables, and addresses to look at; its number when it is emptied | None is needed: the region's lock is held from the look to the last drop |

11. **PAN forbids ring 0 the pages of ring 3**, the `Cpu` and the lookup tables among them. So those have two addresses, one for each ring, and `rbp` and
    `lookup` change with the level. Translated code does not notice.
    **Coming from ring 3, the monitor takes from `Cpu` only what an ARM program could set itself** (X, V, SP, PC, flags, FPCR, FPSR, TPIDR_EL0, the exclusive monitor), and never a pointer.
    **A wild store of an ARM program reaches nothing that another program or the kernel uses later**: ring 3 can write its own `Cpu` part and its own return stack, and
    only read `Shown`, the lookup tables and translated code. The monitor writes those through ring 0's addresses.
12. **The monitor's memory that ring 3 must reach** (the `Cpu`, the return stack, lookup tables, translated code) sits at an address chosen at random at each start, between unmapped pages.
    An ARM program could still hit it with a wild high address, which real ARM would refuse. That is a known weakness inside the guest; the VM's border does not depend on it.
    **A wild store of the ARM kernel (ring 0) can hit any of the monitor's memory.** What limits it: the monitor's text and tables of constants are read-only with CR0.WP set, its data and
    stacks lie between unmapped pages in the random slot, and a fault with an address in the slot stops the VM with a message. Test builds also check a sum of the monitor's text and a mark
    at both ends of each data block at every exit.
13. **What we do not know is an error, loudly.** An unknown word, system register or context bit ends in `Undefined` with a log line. Never a guess.

## 10. How a change is checked

| Part | Check |
|---|---|
| `a64` | Every encoding of a published ARM table decodes, and nothing the table lacks; registers and extensions are the table's; `against-llvm`: outside SVE, SME and AMX, each word prints as LLVM prints it |
| `xlate` | `a64-tests`: each case's registers, flags, FPSR and memory equal the ones a real ARM chip gave; again with each memory access made to fault and then done by hand, which takes the state from before the instruction. Blocks of many instructions too, also interrupted after every host instruction and with each access made to fault once, which must find the state between two instructions |
| Order of memory | `litmus`: several vCPUs store and load at once, in every way that ARM orders, and no round may end as ARM forbids. In a process, on Intel and AMD; in a VM through the bare program `order`, at both levels, inline and by hand |
| `cache` | Random insert, link, drop from several threads; no lookup ever returns a unit whose frame or mapping was dropped, one that a drop overtook between copy and `place` among them |
| `mmu` | Random page tables: `walk` equals a plain model of the ARM manual; `Shadow` on a simulated machine with store buffers and a TLB that fills by itself, at random and interrupted at every step |
| Which code a vCPU runs | `monitor`'s [order model](../crates/monitor/src/orders.rs): the real cache, runtime, regions and spaces with a small guest, in every order of the vCPUs' steps that there is time for; no vCPU runs what an ARM CPU could not find there any more. A change to what `Codes`, or any other part of these, is asked for changes the model's guest in the same commit: otherwise the model goes on asking as before, passes, and shows nothing of the change |
| Monitor | Bare ARM test programs in `run-vm`; the same ones run on real ARM hardware |
| All | Traces against QEMU's translator, block by block |

## 11. Conventions

Rust 2024, the toolchain in `rust-toolchain.toml`, `#![forbid(unsafe_op_in_unsafe_fn)]`. License: GPL-2.0-or-later OR LGPL-3.0-or-later. No code copied from GPL or unlicensed projects; from an MIT or
0BSD one only with its notice, named in the commit. No Apple code in the repository, nor anything translated or recorded from it. No names of machines, people or paths in any text.
