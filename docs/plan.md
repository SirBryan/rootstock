# Plan

What is built, in which order, and when each step counts as done. [INTERFACES.md](interfaces.md) says how the parts meet. First version, 2026-12-26.

**The goal:** arm64 macOS 27, Apple's kernel and libraries as Apple ships them, on an ordinary x86-64 PC under Linux and Windows, at native speed or
better: as fast as the same program compiled for x86-64 and run on the host itself. It is measured so, program by program, by `cargo xtask speed`. The stages below ask for less on the way. Today, under QEMU's own translator, a start costs 15 times the CPU time of an x86-64 macOS's, and common programs run 8 to 87
times slower.

**The second goal**, since 2026-12-26: the same arm64e code on plain arm64 hosts, whose CPUs lack what Apple's have (pointer authentication, LSE atomics, 16 KiB pages and more), as close to those hosts'
native speed as it goes. It is proved with a small Linux and arm64e programs under QEMU on a Cortex-A72; a full macOS there is not part of it.

## 1. Settled

| Question | Answer | How we know |
|---|---|---|
| Where the translator runs | In a monitor on the bare CPU of a KVM VM, with the CPU's own page tables | Research; the prototype measures it |
| Registers | 11 ARM registers fixed in x86 ones, the state behind `rbp`, the return stack in `rsp` | The prototype's design; its figures pick the 11 |
| Pointer signatures | Signing gives the plain pointer and checking never fails, on every host. System Integrity Protection stays on in a macOS guest: it does not depend on signatures | The owner's choice: speed over this protection. macOS 26 starts to its desktop so, under QEMU |
| Tags on address spaces | Not needed; used where the CPU has them | Ryzen PCs have none; macOS marks its kernel and shared libraries global itself |
| Address width | 47 bits for programs and 47 for the kernel, as x86-64 has | Read from XNU's virtual machine configuration |
| SVE, SME, the performance monitor | Not offered to the guest | macOS runs without; it uses NEON then |
| QEMU | Stays outside the VM, with the machine and all devices | Section 2.3 |
| The guest's side | Unchanged: Ambrosia, macOS, our kexts and Metal bundle, all as ARM code | Section 2.4 |

Open, and measured first: code quality on real programs, and the price of page-table upkeep (section 5).

## 2. The pieces

### 2.1 Translator (`a64`, `state`, `xlate`, `cache`)

One compiler, with one side table and one file form: one pass over a page's reachable code, flags joined with their use, fused pairs (address pairs, compare and branch). It is the prototype's translator, cut into
units with side tables. **A second, careful one is not worth building** (below): what is left to gain inside a function is small, and the one pass can take it. For M7 the hottest functions go through the same pass a second
time, together with the small ones that they call.

**Each unit has registers of its own**: 8 registers are in place wherever units meet, and 3 are each unit's own ([interfaces.md](interfaces.md), section 3). Before, a loop
alone could choose, and 11 registers were the same everywhere. Of all x86 instructions that a program executes, by exact count on 2026-12-26, these load or store an ARM register:

| | lua | awk | tcc | python | sort | sqlite | gzip | sha256 | sha3 |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| 11 registers for all | 25 % | 21 % | 21 % | 23 % | 29 % | 25 % | 26 % | 13 % | 10 % |
| 8, and 3 for each unit | 18 % | 13 % | 15 % | 17 % | 15 % | 18 % | 31 % | 15 % | 11 % |
| All x86 instructions | -5.3 % | -6.5 % | -3.8 % | -6.3 % | -10.0 % | -5.6 % | +5.0 % | -0.9 % | +1.8 % |

The hashes and `gzip` lose, as their loops want more registers than there are and the choice doesn't look at each step. Choosing costs time: translating takes 30 % longer. Not worth their rules, by an earlier count: a callee
that says which registers it leaves alone (0.3 to 0.6 % of the instructions), and taking temporaries for dead that the ABI calls so (0.5 to 1.2 %). What is left is mostly ARM code that saves registers for its caller, so the
unit gains there only where it has the call's other side too.

Four more were tried on paper, the first two over the same units and exact counts, and are not in:
- **Giving registers out anew at each instruction, by which is used next**, and not once for each loop. By a model of it with the same 3 registers, SQLite would execute 3.8 % fewer x86 instructions than with the maps, and awk 1.5 %,
  Python 1.4 %, the C compiler 0.8 %, sort 0.4 % and Lua none. Moves between registers, which it needs where ways meet, are not in that. Not worth a second allocator.
- **Joining a small function with its caller when both are on one page.** Of all calls, 5 % in Lua and at most 0.5 % in awk, the C compiler, Python, sort and SQLite go to a function that is on the caller's page, calls nothing and runs
  10 instructions or fewer. On whatever page, it is 21, 27, 11, 19, 19 and 6 %. So it needs units that span pages.
- **Testing once, in front of a loop, whether its LDPs and STPs have aligned addresses**, and not in each turn. In the loop that would gain most, that is 2 of some 23 micro-operations a turn. The way for an address that isn't aligned
  comes back into the loop, so there would have to be two versions of it. All such loops are 1.4 % of the time in macOS's kernel, so it would gain at most 0.3 % of its translated cycles.
- **Not saving the flags in front of a branch or a call whose target writes them before it reads any.** The saves that stand right at a direct way out to such code are 0.25 % of the x86 instructions that Lua executes, 0.16 % of the
  C compiler's, and 0.04 % of Python's and SQLite's. A unit would have to go when another one that it leads to changes.

Three were built, measured and left out:
- **Moving a pair of registers with one move of 16 bytes**, through a vector register, for LDP and STP of two X registers. The programs execute 1.0 to 3.3 % fewer x86 instructions, and take no fewer cycles: the C compiler +0.2 %,
  Python 0.0, Lua +5.6 %, awk −0.7 %, sort −0.6 % (Intel, `dist`, 26 December 2026). A pair is mostly saved with its higher register first, which needs a shuffle: 3 instructions and 16 bytes instead of 4 and 18.
- **BMI, LZCNT and POPCNT for the monitor's own code.** The translator executes 3.0 % fewer instructions in 1 to 2 % fewer cycles (Core Ultra 9), and page faults, `fork`, `exec` and `mmap` take as long as before (Zen 4, `dist`,
  26 December 2026). It would take a check before any Rust runs, as an old CPU would stop at such an instruction without a word.
- **Keeping a register that a loop writes first at hand at its head as soon as one way there has it there**, and not only if the way that is taken most does. It saves stores in SQLite's loops and adds loads and stores to awk's.
  Against the maps as they are, SQLite executes 0.8 % fewer x86 instructions in some 0.9 % fewer cycles, and awk 0.4 % more in 1.2 % more; Lua −1.1 %, Python +0.7, the C compiler −0.3 and `gzip` 0.1 % of the cycles
  (Core Ultra 9, 68 rounds, `dist`, 27 December 2026).

**A second round for hot code** is not worth it by what was tried. What could it gain? C: user cycles, measured on a quiet Core Ultra 9 with the change made in the ARM programs, or in a trial. I: x86 instructions executed, by exact counts or a
model, which are upper bounds (2026-12-26).

| | awk | lua | sqlite | tcc | python | |
|---|--:|--:|--:|--:|--:|---|
| Callees of up to 40 words joined with their callers | -7.6 % | -6.1 % | -3.2 % | +1.4 % | -0.4 % | C |
| Callees of up to 200 words | -5.5 % | -8.0 % | -1.3 % | +11.7 % | -0.6 % | C |
| Flags that stay in EFLAGS through every return | -2.2 % | -2.0 % | -4.3 % | -4.2 % | -3.5 % | I |
| Registers by next use, without the moves that takes | -1.5 % | 0.0 % | -3.8 % | -0.8 % | -1.4 % | I |
| Only code that has run, by counts from an earlier run | +6.9 % | +1.5 % | -1.5 % | -4.5 % | -5.7 % | C |
| All hot code laid side by side | | | +2.1 % | | -0.1 % | C |

None of them is worth its rules by itself. **Joined calls are closed**: 6 to 8 % on two programs and nothing on two others, as an upper bound, with 3 % of macOS's time in calls and returns to win from, for units with words of two pages. What Python and the C compiler gain in the fifth line is the runtime's work for fewer units, not better code (section 4). For
comparison, a native compiler with a profile makes Lua 10 % faster and the C compiler not at all. Vectors of 256 bits made of pairs of 128 help only programs like SHA-256, and a table for each hot indirect branch would bring
Lua and Python 3 % at most.

The register plan is data. A second plan for CPUs with 32 general registers is a new table and a few new encodings, not a new translator.

### 2.2 Monitor (`mmu`, `gic`, `monitor`)

- **Start.** Not an operating system and no EFI: a flat file of some hundred KB that QEMU places in memory. Every vCPU begins in 64-bit mode at its first instruction. It builds its own page tables, then
  runs Ambrosia at the address where the ARM machine has its firmware, translated, with the ARM page tables off.
- **ARM page tables off** means addresses are physical. The x86 tables are filled in the same way, page by page as they are touched: only a kernel's first steps run like that.
- **Vectors.** Page faults, invalid opcodes and general faults go through the side table to ARM exceptions. External interrupts and requests between vCPUs follow rules 2 and 5.
- **System registers.** The ones that change translation or paging (SCTLR, TCR, TTBR, MAIR, CPACR, PSTATE.PAN) are written in one place. All others are stored and given back, each on a list.
  Unlisted ones are an error with a name.
- **No routines that do what a whole kernel function does**, for page tables, copying and zeroing. By samples of the CPU's counters (macOS 26, 4 vCPUs, 26 December 2026), macOS spends 2.2 % of the cycles in which a CPU is awake in such functions and
  in entering and leaving exceptions while it starts, and 4.3 % while a shell starts programs, plus 1 to 2 % in assembly that isn't told apart. That is all they could gain, and each has to know one kernel's code.
- **Interrupt controller and timers.** GICv3 with its CPU interface, as macOS uses it, and GICv2m's message frame. ARM timers are x86 deadline timers.
- **All vCPUs.** PSCI `CPU_ON` wakes a waiting vCPU. Requests between vCPUs are x86 interrupts, answered at the `dsb`.

### 2.3 QEMU

What of the `vmapple` machine is tied to QEMU's ARM target, read in its source:

| Part | Tied? | In our accelerator |
|---|---|---|
| AES engine | No | The monitor is it for all that macOS does (`aes`), which makes 130,000 accesses in a start. For anything else, QEMU's |
| Boot disks, configuration, clock, PCI host, USB, our GPU device, serial port | No | As they are |
| ARM CPU object: identity registers, start address, PSCI through `hvc` | Yes | Kept as the vCPU's outside form. Its thread runs an x86 vCPU. The identity values go to the monitor at the start |
| Interrupt controller `arm-gicv3`: its CPU interface is part of the ARM CPU model | Yes | A class of our own, as HVF has one: it takes the devices' lines and passes them to the monitor |
| GICv2m | No | As it is |
| Room for the GPU's shared memory past RAM: from the CPU's address width | Yes, by one value | We report 39 or 40 bits, whichever the host's virtual machines can map |

So the machine stays in `qemu-system-aarch64`. QEMU chooses accelerators per host and target; ours is new for "ARM target, x86-64 host". `kvm_enabled()` stays false there, so ARM's KVM code is never
entered. Size, by the nearest relatives: HVF's ARM part is 3,000 lines, its common part 700, its interrupt controller 900; ours needs no register-by-register exits, so about 2,000 in all.

It gives: memory slots from QEMU's memory map (RAM, the GPU's shared memory, firmware), device exits, doorbells as `ioeventfd`s, message interrupts, stop, reset, and the guest's registers for QEMU's
monitor and debugger.

### 2.4 The guest and `reims-ctl`

- **Ambrosia** runs translated and needs no change. It counts on: a start in EL1 with paging off, the machine's memory map, `hvc` for PSCI, the counter's frequency register, an answer for the clock Pinned until its next release: revision 46bcc124a6fcdbdfd18b0dfbd01be2f50f381c32, the first that leaves the kernel as it is here; its image's SHA-256 is bb819d31c861671b5ed2606c8b117ca8d8f511892b0f43371ffc8becf9f1ac18. 0.1.6 and earlier start macOS too, but change its kernel.
  device's identity register, and nothing at the addresses it tests for devices. A QEMU without our accelerator gives it all that today.
- **Our GPU device, kexts and Metal bundle** see the same registers and rings. The one thing to look at: memory the device shares with the guest must be mapped with the host's own cache type.
- **`reims-ctl`** picks the accelerator by itself where KVM is there and the CPU suffices, and TCG otherwise. The monitor's file ships beside QEMU, as Ambrosia's does. No setting.

### 2.5 Suspend and resume

The monitor and `run-vm` do it, for the programs of `bare` and for Linux; QEMU's side is open. A session of macOS costs a whole start and login today. A machine whose state has been saved could go on where it was: the same disk and the same
programs. The contract for it is in [interfaces.md](interfaces.md), section 8.

**The rule: only what ARM's architecture knows goes out, in a form of its own, never the monitor's memory.** So a state outlives the monitor that wrote it. What the monitor keeps besides is a cache of that and of the
guest's memory, and a new monitor makes it again.

| State | Where it is now | |
|---|---|---|
| X0 to X30, the stack pointers, PC, PSTATE, V0 to V31, FPCR, FPSR with QC | `state::Cpu`, `Place` | Goes out |
| EL1's registers for translation, exceptions and threads; TPIDR_EL0, TPIDRRO_EL0 | `Place`, `Shown`, `Private` | Goes out |
| CSSELR, CNTKCTL, both timers' CTL and CVAL, MDSCR, MDCCINT, the OS lock, breakpoints and watchpoints, the ten halves of the PAC keys | `Place` | Goes out. The keys sign nothing here, but the kernel can read them back |
| Whether a vCPU is on, and orders to start that it hasn't followed yet | `el1::psci::Power` | Goes out |
| A kick that a vCPU hasn't had yet, for a lock that macOS waits for | `KICKS` in the monitor | Goes out, a bit for each vCPU. Without it that vCPU would sleep until its next interrupt |
| Each interrupt's enable, group, priority, route, trigger, pending and active; each vCPU's mask, binary points, mode, active priorities, group enables, and whether its redistributor is awake; the distributor's groups | `gic` | Goes out |
| The SPIs' lines, and rises not yet taken over | `Shared.level`, `Shared.raised` | The VMM's: it saves both words as they are |
| The virtual counter | `Shown::cntvct_offset`, from the time-stamp counter | Goes out as one count, read after the last vCPU has stopped, as nothing that anybody has seen may be later. The new monitor makes an offset by which it goes on from there, on its own host's rate. **So the time in between doesn't exist for the counter**, the deadlines of the timers included; why, see *The clock* below |
| The AES engine: key word, beginning, mask, status, last flag, words of an unfinished command, and whether it is QEMU's | `aes` | Goes out. The keys don't: the new machine has them in its `Boot` |
| RAM, the firmware's memory, memory that devices share with the guest (`Shared.plain`), every device | QEMU | QEMU saves it, but for `plain`: that it makes anew from where the devices are |
| Shadow tables, watches, address spaces, what is known of faults and sites | `mmu`, `host`, `tables` | Made again by faults |
| Units, lookup tables, links, return stacks, and the places in units where an exception stopped a vCPU | `cache`, `runtime`, `host` | Made again, from the translation file. A page's code is found by its digest, so the file may have changed meanwhile |
| Maintenance that a `DSB` has to finish | `Private::unfinished`, the logs | None is left: a new monitor has nothing that is older than the guest's memory |
| The exclusive monitor and the event register | `Cpu::excl_addr`, `EVENTS` | The first is open, the second set. ARM allows both at any time |
| Hints of the interrupt controller, `told`, the marks, the timers' lines | `gic`, `percpu`, `Place` | Every vCPU goes in with the marks for a line, a timer and a look, so all three are asked anew |

**What the guest has been promised, and has to find again**, or the resume is refused with a line that says which:
- the number of vCPUs and SPIs, the memory map, the width of physical addresses, and the counter's frequency;
- the identity registers, by their values as the guest reads them: it looks once and never again. They are in the state, and the machine that goes on shows them again, whatever its own are. It refuses them field by field, where they promise something
  that this monitor or this CPU can't do (`Identity::covers` in `el1`). So a monitor with a new feature ends no saved session, and the same comparison answers for a state that was moved to another PC;
- what a signed pointer looks like: signatures are left out, so it is the pointer itself, and the guest's memory is full of them. If that ever changes, a state from before it has to be refused, or runs in the old way;
- the line size of the caches, and the block that `DC ZVA` zeroes.

**How the vCPUs come to a whole moment.** `Shared.park` does it today: each stops between two ARM instructions, those that sleep and those that are switched off too, writes its registers and calls parked. Nobody has to wait for a parked one. Four things belong to that:
1. **A vCPU that sleeps in a call is in the middle of an instruction.** `AwaitKick` has its answer in X0 already, and PC is still at the `hvc`: done again, it would ask for function 0. So a sleeper is shown *behind* its `WFI` or `HVC`,
   and the resume ends its wait, which ARM and PSCI allow at any time. One in `SYSTEM_SUSPEND` is shown with orders to start. That holds for what is shown alone: the vCPU itself stays where it is, as this machine may go on.
2. **The registers' places are always current**: a write of TTBR0_EL1 that is noted and not done (`Private::switched`), or a timer's deadline that a unit has moved, is one that the host has not acted on yet, and a new monitor acts on what is there.
3. **The shared part is written by the last vCPU that parks**: from then on nothing of it changes, so nobody waits. It does what a command of the AES engine may have left to do, first.
4. **Each park has a number.** The VMM may ask again before the slowest vCPU has come back from the time before, and would then count that one twice. So `park` is 0 or a number that goes up, and the vCPUs are counted by it, those that are switched off among them.

**How a machine is resumed.** The VMM starts the monitor as for a first start, with `Boot.state` naming the bytes. The first vCPU checks them, sets up the interrupt controller, the power words, the counter's offset, the engine, and every vCPU's registers, while the others wait. Each then goes on
where it would else wait for PSCI's orders, once its switch says that it is on. It goes in with `LOOK` set and all levels taken over anew. A reset later starts at `Boot.arm_entry` as ever, with no state.

**A state is used once.** As soon as the guest runs, its disk goes on from there, and the memory in the state knows of a disk that is no more: a second machine from the same state would write over the first one's file systems.
So the VMM marks a state as used, on the disk and for good, *before* the first ARM instruction, and refuses it if any file of the machine has changed since it was saved: the disk, the auxiliary storage. Beside the state stand the QEMU, the monitor and the form that it is for.
Who saves writes to another name, then syncs, renames, and only then ends the old machine; the file goes once the new one runs. A save that was cut off leaves that other name behind, with the user's memory in it, so the next
start of this machine removes it. A state never lies in memory that programs share (`/dev/shm`), where it would outlive whoever wrote it and nobody would count it.
(A test without a disk may take one state twice.)

**How it is seen that a file has not changed:** by its length and by the time of its last change, in nanoseconds, for every file of the machine, those that a disk is an overlay of included. Nobody reads a whole disk to find out. So one gap stays: a disk that somebody puts back
with other contents, the old length and the old time is taken for the right one, and a copy that keeps times does just that. A disk that has no such time, as a partition or a logical volume that the guest may write to, can't be told from a used one: such a machine isn't saved, is told so, and runs on.

**When a state is refused, the machine starts anew, and its disk is as after a power cut**: the user logs in again, macOS repairs its file system as it does after one, and documents are as their programs last saved them. The user is told which it was, and why, before that start, and nothing deletes the state meanwhile.
So suspending must never be the only copy of anything: it stands in for leaving the machine on, not for saving. Before it saves, whoever asks for it could have the guest write its files out, which makes that case mild.

**What the seconds are.** The mark: from the command to a desktop that can be used in less than 5 s with 8 GiB of memory. Measured on 27 December 2026, macOS 26 with 8 GiB on a host with Intel's graphics (Iris Xe), three runs, the memory packed by QEMU's own zstd streams: 3.4 to 3.6 s to suspend, and 2.0 to 2.5 s from the new QEMU's start to the first right picture.
The new QEMU was up after 0.15 to 0.26 s there, and loading the memory, 2.7 GiB packed in eight streams, took 1.75 to 1.91 s of the rest. Not packed is for fast disks. The monitor's part is some 30 KB of state, then faults and units for what the guest touches first, as after any switch to a program that ran a while ago.
The memory decides, and it is best read whole into large pages of the machine's own, before the guest runs. What a state that isn't packed takes, measured on 27 December 2026 on two hosts with NVMe disks and much other work, one for each row, with a file that was not in the host's memory, read by 4 or 8 threads in pieces of 2 MiB:

| Memory | Read | Private memory, 4 and 8 threads | Shared memory (`memfd`), 4 and 8 |
|---|---|---|---|
| 4 GiB, half of it zeros | 2.07 GiB | 1.12 s, 0.99 s | 1.03 s, 1.01 s |
| 4 GiB, no zeros | 4.00 GiB | 2.31 s, 2.11 s | 2.15 s, 2.12 s |

So it is half a second for each GiB that isn't zeros, whichever kind of memory it is. Worked out from that, 8 GiB take 2.0 to 2.3 s if half of them are zeros and 4.2 to 4.6 s if none are. Pages of zeros need not be read, and all of it is in large pages afterwards. A file mapped privately is there at once,
but each page of 16 KiB that is touched first costs 55 to 190 µs, and it has small pages for good.

The reading should begin before the VMM and its graphics device are up. QEMU's own streams can't: QEMU reads them itself, once it is there. That costs little where it is up at once, as above, and more on NVIDIA, whose Vulkan takes 2.4 s to open: there an unpacked state, read by the starter meanwhile, may be the faster way. Nobody has measured it.
To read it while the VMM still starts, a starter makes the memory and hands it over: a memfd that is sealed against shrinking (`F_SEAL_SHRINK`), as the kernel lets the graphics device share no other. The starter sees to that before the start, or the machine could never be saved.

**What the design leaves to others to answer:**
- *The graphics device* saves and loads its state for x86-64 guests, on AMD and Intel and not on NVIDIA. Nothing in that is bound to the kind of guest, but for two things: it takes up its way for interrupts again after a load, and ours is another; and it puts pieces of its memory into the
  guest's addresses after the load and before the guest runs. For the monitor that is `Shared.plain`, as at any time.
- *The small devices of `vmapple`*: the AES engine, the firmware's block device, the configuration, the clock and the one for panics have no saved state in QEMU yet, and QEMU doesn't say so.
- *The clock.* The guest's counter stands still while its state is away, however long that is, and so its time of day is behind by the pause. macOS reads the machine's clock when it starts and when it wakes from its own sleep. The graphics device tells the guest of the resume, and the guest's driver for it is to have
  macOS set its time from the machine's clock then, as at a wake; the clock has the host's time behind a load and behind a stop, and QEMU's tests look at that. That driver isn't there yet. Until then only the network helps: with its cable out and in again macOS asks its time server, if it was running long enough to see it.
  The other way, a counter that goes on later by the pause, was tried on 27 December 2026 and is not in the contract. macOS 26 bore jumps of up to 12 hours, without a report of a hang and with its time right, but Safari's open WebGL page lost its picture: on macOS 26 at a jump of 2 minutes, on 27.3 in a save that took 18 s.
  The likely cause is in WebKit's public source: a page waits at most 15 s for the process that draws, by a clock that follows this counter, and gives up if a longer step falls into such a wait. That fits all eight steps tried, of which three stayed below 15 s; no start has proven it. Any other program's wait is hit in the same way.
  Linux went on as well, but after hours it reported CPUs that hung, and a program with a time limit of its own ended early.
- *The network* answers about 8 s after that. Connections that were open are gone: with QEMU's user-mode network they end with the old QEMU.
- *A state holds all of the guest's memory*, and so passwords and keys. **It lies on the user's disk, never leaves their computer, and has the same rights as the VM's disk image.**

**The thinnest proof, and what comes after it.** Each step has its pass mark:

| Step | Done when |
|---|---|
| 1. A bare program in `run-vm` on one vCPU, stopped at a random moment, put into a new monitor, and gone on | All programs of `bare` say what the chip said, stopped 100 times each at random moments. That has the registers, EL0 and EL1, page tables, timers, interrupts, exclusives and code that changes itself |
| 2. The same with several vCPUs, and twice from one state | The programs with 4 vCPUs too, `order` and `wakes` among them. Planted faults show in it: a register left out, an interrupt that was active or pending, a line that went down while all were parked, the counter not set back, a lost kick, a job of the AES engine that was left, a second park that counts a vCPU of the first |
| 3. Linux in `run-vm` | It goes on in its tests, 100 of 100, and what it has compiled before runs again from the translation file |
| 4. Linux in QEMU with a disk and network | Its files are whole after a resume in the middle of a copy, by their sums. A state is refused by a machine with other numbers, by name |
| 5. macOS without our graphics device, over SSH | It goes on after a resume, ten times one after the other; its log has no complaint of ours, its clock is right within a minute |
| 6. macOS on its desktop | The picture is there, an app that was open goes on, and the seconds from the command to the first click that is answered |

**What is left.**

| Part | What | Needs |
|---|---|---|
| D. QEMU | Section 8's order of steps; memory by the way that is faster; the state of `vmapple`'s small devices; steps 4 and 5 | Its own test: a stand-in monitor that writes known bytes and checks them |
| E. The graphics device | Its way for interrupts after a load, with our accelerator | D |
| F. `reims-ctl` | arm64 allowed; where the file is, that it is used once, and a plain start when a state is refused | D |

### 2.6 When the host sleeps

Open: no host was put to sleep to see. By the documents the guest's counter jumps by the whole time that a laptop's lid was closed, at least in one of the two ways to sleep:

- **Suspend to idle**, which Linux can always do: the CPUs stay in their deepest idle states ([sleep states](https://docs.kernel.org/admin-guide/pm/sleep-states.html)), and a time-stamp counter that the CPU calls invariant runs on in those. A vCPU's counter is the host's plus an offset
  ([KVM_VCPU_TSC_OFFSET](https://docs.kernel.org/virt/kvm/devices/vcpu.html)), so it runs on as well.
- **Suspend to RAM**: the CPUs lose their power and the counter may begin anew. What KVM gives a vCPU then its documentation doesn't say. What follows doesn't depend on it.

macOS bears a jump, but Safari's pictures don't (2.5, *The clock*). A Mac's own counter stands still while it sleeps. So the VMM has to make the sleep not exist for the counter, as a suspend does, and it can without the monitor:

1. It holds one of systemd-logind's [delay locks](https://systemd.io/INHIBITOR_LOCKS/) for `sleep`, and is told by `PrepareForSleep(true)` before the host sleeps. It has 5 s unless the host is set up otherwise.
2. It takes every vCPU out of `KVM_RUN`, as for any stop of the machine. None has to be parked, as the monitor's memory stays. Then it notes the host's counter and every vCPU's offset, and lets go of the lock.
3. At `PrepareForSleep(false)` it reads the host's counter again and sets every vCPU's `KVM_VCPU_TSC_OFFSET` to what it was in step 2 plus the first reading less the second, one difference for all, so that the vCPUs still agree. That is right whether the counter ran on or began anew. It writes each vCPU's
   deadline (IA32_TSC_DEADLINE) again, as KVM's own timer for it was set by another offset, and its documentation doesn't say that it goes with that. A timer that comes too early is no matter, as the monitor looks what is due. Then the vCPUs run, and it takes a new lock.
4. The guest's time of day is behind by the sleep, as after a resume, and what helps there helps here: 2.5, *The clock*.

Where there is no logind, a VMM sees only afterwards that the host slept: CLOCK_BOOTTIME has gone on and CLOCK_MONOTONIC has not. vCPUs may have run by then and seen the jump, so nothing is moved back, and the log says that it happened.

**What there is**: `run-vm` does steps 2 and 3 (`src/sleep.rs`), in a test that needs no sleep: no vCPU runs for 0.3 s, and the offsets are moved as if the host's counter had run on by three minutes, or gone back by as many. Two vCPUs that read the counter all the time see neither a jump nor a step back,
between them too, and the timer comes when it is due. QEMU does steps 1 to 3, and 2 and 3 at every stop of the machine, so that a pause of any kind is no time for the counter; its tests stop the machine for seconds, and play logind's part to it. It is off unless `x-counter-stands=on` is given,
until the guest's graphics driver sets the time: a guest that is hours late after a night is worse than a page that may lose its picture. With the switch on, a WebGL page in Safari kept its picture and went on through four stops of macOS 27.3 of 20 to 60 s (28 December 2026), and the time of day was behind by all of them together.
**What is left**: one sleep of a real laptop, 3 minutes with the same page.

## 3. How it is tested

| Level | Test | Runs on |
|---|---|---|
| Instruction | Generated words with random states, recorded on a real ARM chip once, compared for ever. Again with each memory access made to fault | Any x86-64 host, seconds |
| Unit | Every way through a finished unit is followed in its x86 code, to see that each ARM register is where the unit's rows say, in units of random programs and of whole program files. Nothing runs, and nothing is asked of the translator (`a64_tests::places`) | Any host |
| Block | Blocks with their state and memory, taken from a QEMU guest while it runs, replayed in a process, and compared with what QEMU's translator did. Thousands of blocks of real macOS code. The recordings hold Apple's code, so they stay in the lab | Any x86-64 host |
| Several CPUs | Litmus tests of the ARM memory model, and code and page tables changed by one vCPU while others run | Intel and AMD |
| Bare machine | Small ARM programs for page tables, exceptions, timers, interrupts and PSCI. The same ones under Apple's hypervisor say what is right | `run-vm`; a Mac |
| Linux | An arm64 Linux with 16 KiB pages and 47-bit addresses to a shell, then its own tests | `run-vm`, then QEMU |
| macOS | 26 to SSH, to the desktop, then 27 | QEMU |

**When something goes wrong in a guest**: a build of the monitor keeps the last thousand units per vCPU. The same guest, same disk, runs under TCG with the same recording. The first difference of a
block's outcome names the instruction. This tool is built in M3, before macOS needs it.

## 4. Stages

| | Done when | Where it stands, 2026-12-26 |
|---|---|---|
| **M1 Speed proof** | On Intel and Zen 4: the 13 small programs of `cargo xtask speed` at 40 % of native or more in the middle, none below 20 %. Page churn (map, touch, drop, on 1 and 4 vCPUs) at 25 % of an x86-64 guest's rate or more | Passed: about 60 % in the middle; page churn at 65 % on 1 vCPU and 35 % on 4 |
| **M2 Instructions right** | Every recorded case equal to the real chip's, faults included. Every word in macOS 27's kernel and shared libraries is translated or on a list of those that need not be | The recorded cases pass on Intel and AMD, but for the differences of section 6. Sequences and rare operands are being widened |
| **M3 Linux to a shell** | One vCPU in `run-vm`, then in QEMU with a disk and network. 100 starts, no failure | 100 of 100 in `run-vm`, on 1 and 4 vCPUs. Passed: in QEMU, 133 of 133 starts on 1 and 4 vCPUs, and its tests on 1, 2 and 4 with a disk and network |
| **M3b Translations kept** | A second start of the same guest takes its code from the translation file: less than a tenth of the first start's translations are made again. A start with the file cut short anywhere works | Passed: a second start of Linux makes 56 units again, of the first one's 5,134, and gets to its shell in 0.27 s, not 0.43. A second start of macOS 26 makes 13,017, of the first one's 513,819, and is well ahead for 80 s. Then it falls behind, as each flush of the shared libraries has it read pages of the file again |
| **M4 macOS 26 to SSH** | One vCPU, then again with 2. No unknown register or word in the log | Passed, on macOS 26.6.2: SSH answers with 1, 2 and 4 vCPUs. On 2 and 4 a replay of 41,986 instruction cases inside macOS, six times over, has no wrong answer. It says that System Integrity Protection is on, and is shut down from inside. The log has no unknown register or word |
| **M5 Desktop with our GPU** | Finder, Safari, Terminal, a video. Shut down and start again. An hour without a crash | Passed, on macOS 26.6.2 with 4 vCPUs and an AMD integrated GPU: 61 minutes in one piece at 10fbacc3, no new crash report, shut down from inside. Thirteen rounds of Safari with pages, a film and moving canvases, QuickTime with H.264, Finder, Settings, Notes, Preview, Calculator, TextEdit and Terminal, a window resized and moved; 594 rounds of checked work in Terminal (a script compiled, ruby, gzip and libcompression against a reference) without a wrong answer. Two starts before it, of 38 and 23 minutes, were shut down the same way. Open: it is slow under load. In 22 minutes ordinary programs waited 0.1 s or more for a turn 422 times, 139 s in all, mostly because others wanted the vCPUs. Of that, at most 1.8 s at once is known to be ours, by later counts: the cache's lock, held while room is made for units |
| **M6 All vCPUs, 3 times TCG** | 4 and 8 vCPUs. SSH after a third of TCG's time or less, on the same PC. The litmus tests clean on Intel and AMD. macOS 27 as well | Passed: SSH answers after 19 % of TCG's time, with 4 and with 8 vCPUs (table below). The litmus tests are clean on a 13th-generation Core and a Zen 4, with 4 vCPUs and with two sets of 4 side by side. macOS 27.3 starts and answers over SSH with 1, 2, 4 and 8 vCPUs. By the owner's rule it isn't run under TCG, so there is nothing to compare. **Give a VM no more vCPUs than the host has CPUs for it.** Whoever has a lock may be without a CPU then, and the others wait: with 8 on 4 CPUs SSH took 34 to 39 s and 97 to 101 s of CPU, with 4 on the same 26 to 38 s and 58 to 71 s |
| **M7 Native speed** | Real programs in the VM as fast as their x86-64 builds on the host, in the middle, by `cargo xtask speed`. Kernel and libraries translated on the user's computer. First start of an app within a fifth of its second | 80 % in the middle for ten real programs on Linux with a translation file, 74 % with nothing translated, from 58 % (Python) to 108 % (SHA-256), on a Zen 4. A build of 65 short compiles: 95 % on one vCPU and 73 % with four compilers at a time. The second round for hot code is not begun |

### How fast macOS starts, for M6

Seconds from the start of QEMU, macOS 26.6.2 from a disk that has started before, on a Ryzen 7 8745H (Zen 4) on which others used a CPU at most, 2026-12-26, monitor of 1282a6b8. No serial
console, no translation file. TCG is QEMU's own with a thread for each vCPU, and has the same firmware and disk; it ran once each.

| | 4 vCPUs | TCG | | 8 vCPUs | TCG | |
|---|--:|--:|--:|--:|--:|--:|
| SSH answers | 15.2, 15.5 | 80.0 | 19 % | 13.2, 14.2 | 73.5 | 19 % |
| A login over SSH is done | 16.5, 16.7 | 96.8 | 17 % | 15.2, 15.7 | 90.8 | 17 % |
| The process `loginwindow` has started | 7.3 | 33.8 | 22 % | 7.3 | 36.2 | 20 % |
| The process `WindowServer` has started | 7.4 | 82.9 | 9 % | 7.8 | 87.0 | 9 % |

The last two rows are by macOS's own clock, of the processes that run at the login: macOS may have had an earlier one that ended. They say when a process began, not when the screen shows something.

### How fast whole programs are, for M7

This table, that of the kernel's programs, the build's on a Core and that of the monitor's share are from before 12e32dc4, by which code belongs to its page and not to a program. No later table has been made of them.

Milliseconds on a CPU, the middle one of five turns with the least in brackets, by `cargo xtask speed --whole` at f1605c79 on a Ryzen 7 8745H (Zen 4) on which others had 1 % at most, 2026-12-26. The
first start has an empty translation file, the second what the first one left. Cycles and instructions are those of the program's own code in the VM, in times of the native build's (`--whole
--branches`, middle of three runs).

| Program | On the host | x86-64 guest | First start | Second start | Second, of the host's speed | Cycles, times | Instructions, times |
|---|--:|--:|--:|--:|--:|--:|--:|
| awk over a text | 1567 (1532) | 1530 (1521) | 2224 (2209) | 2204 (2170) | 71 % | 1.39 | 1.76 |
| gzip of a text | 693 (690) | 684 (683) | 767 (767) | 777 (759) | 89 % | 1.10 | 1.78 |
| A Lua program | 666 (664) | 633 (631) | 1057 (1041) | 1030 (1026) | 65 % | 1.60 | 1.83 |
| A Python program | 449 (443) | 410 (407) | 1032 (1023) | 772 (769) | 58 % | 1.73 | 1.85 |
| SHA-256 | 435 (435) | 413 (412) | 415 (410) | 403 (401) | 108 % | 0.93 | 1.02 |
| SHA-256 by the CPU's own instructions | 131 (129) | 124 (124) | 156 (155) | 134 (134) | 98 % | 1.04 | 1.43 |
| SHA-3 | 299 (297) | 289 (287) | 411 (408) | 403 (398) | 74 % | 1.36 | 1.45 |
| sort of a text | 509 (498) | 372 (370) | 538 (484) | 493 (470) | 105 % | 1.24 | 2.15 |
| SQLite's speed test | 1025 (1018) | 988 (984) | 1473 (1466) | 1349 (1336) | 76 % | 1.32 | 1.91 |
| A C compiler on a large file | 393 (387) | 329 (324) | 599 (595) | 540 (535) | 73 % | 1.57 | 1.93 |

In the middle (geometric mean) the second start has 80 % of the host's speed and 73 % of the guest's, the first one 74 and 68 %. The host has its CPU's mitigations on and neither guest's kernel has,
so what a kernel does is dearer on the host. In `sort` and the C compiler the host and the guest differ by that part, as their own code takes as many cycles in both, to 3 %.

**More instructions, and not worse ones, are what the programs' own code loses by.** In each program but the hashes the CPU does more of them in a cycle than natively, and it guesses about as many
branches wrong: in all 29 to 38 million in awk, gzip and SQLite, 0.5 to 7 % away from native, and 7.4 million instead of 6.8 in Python, 12.7 instead of 11.5 in the C compiler. Lua's lost time is
nearly all in its own code. Of what Python loses, about 40 % is outside its own code, in the monitor and the kernel.

### Where the instructions go, for M7

Every x86 instruction that ten real programs execute, by what it is there for, counted by the programs themselves on 2026-12-26 at ad58349c, as
`cargo xtask programs speed DIRECTORY --cost NAME` counts them, and sorted by cause from the units' listings. The programs are those of `scripts/programs`, each built by the same compiler for both CPUs.

| | awk | gzip | lua | python | sha256 | sha256, CPU's own | sha3 | sort | sqlite | tcc |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| The ARM instructions themselves | 54 % | 58 % | 48 % | 51 % | 72 % | 50 % | 75 % | 45 % | 52 % | 56 % |
| Registers loaded from the vCPU | 10 % | 15 % | 12 % | 12 % | 7.8 % | 0.2 % | 4.9 % | 14 % | 14 % | 10 % |
| Registers stored to it | 9.3 % | 8.8 % | 10 % | 9.5 % | 4.1 % | 0.1 % | 3.8 % | 13 % | 9.1 % | 9.2 % |
| Moves, as x86 overwrites an operand | 1.9 % | 0.5 % | 2.1 % | 1.8 % | 0.0 % | 0.0 % | 9.1 % | 1.0 % | 0.8 % | 1.7 % |
| Flags | 7.5 % | 2.2 % | 5.8 % | 6.8 % | 0.3 % | 0.1 % | 0.0 % | 11 % | 9.1 % | 8.8 % |
| Addresses that need an instruction | 1.9 % | 3.9 % | 2.0 % | 2.1 % | 0.6 % | 6.7 % | 3.5 % | 2.3 % | 1.6 % | 2.3 % |
| Constants | 0.5 % | 0.0 % | 0.4 % | 0.4 % | 0.0 % | 0.0 % | 0.1 % | 0.3 % | 0.1 % | 0.2 % |
| Calls and returns | 7.7 % | 2.1 % | 6.4 % | 6.2 % | 0.5 % | 0.1 % | 0.0 % | 7.5 % | 5.0 % | 5.1 % |
| Other branches to a register | 0.8 % | 0.0 % | 5.6 % | 5.7 % | 0.0 % | 0.0 % | 0.0 % | 1.5 % | 2.3 % | 1.3 % |
| Jumps between units and in them | 2.4 % | 1.1 % | 1.6 % | 1.7 % | 0.1 % | 0.1 % | 1.9 % | 2.2 % | 1.9 % | 2.5 % |
| The rest | 3.7 % | 7.9 % | 5.2 % | 2.4 % | 15 % | 43 % | 1.8 % | 2.3 % | 3.9 % | 3.1 % |
| x86 for each ARM instruction | 2.16 | 1.76 | 2.21 | 2.15 | 1.37 | 2.08 | 1.36 | 2.46 | 2.07 | 2.05 |
| ARM for each one of the x86-64 build | 0.91 | 1.01 | 0.91 | 0.96 | 0.75 | 0.69 | 1.09 | 1.08 | 1.02 | 1.02 |
| **x86 for each one of the x86-64 build** | 1.97 | 1.77 | 2.01 | 2.06 | 1.03 | 1.43 | 1.49 | 2.66 | 2.12 | 2.09 |

The floor is native speed: ARM code has about as many instructions as x86-64 code for the same program, 0.91 to 1.08 for each one but in the hashes, which have the use of more registers and of better
instructions. An ARM instruction's own work takes 1.0 to 1.2 of x86. What is above that is ours: registers that have no place in the CPU, 19 to 27 % of all in ordinary programs, then flags, and calls and returns.
Behind them are single instructions: shifted operands and bit fields in `gzip` and `sha256`, and SHA256H, which makes 26 % of what the program with the CPU's own SHA-256 executes.
Nothing is to be had there: each two of the 64 rounds wait 4 cycles for the two before, as in a native build. A block takes 24.7 ns on a Core Ultra 9, which is little more than that, and without the shuffle that brings half
of the state into ARM's order it takes 23.8.

**macOS's own programs** are another mixture. The same count for what macOS 27.3 runs at EL0 from its start to the login and 60 s on, beside two programs of the table, macOS's with the translator of ec584973 and the others with that of 0b49bf3a (2026-12-26):

| | macOS | python | tcc |
|---|--:|--:|--:|
| The ARM instructions themselves | 56 % | 55 % | 59 % |
| Registers loaded from the vCPU | 8.2 % | 7.0 % | 6.1 % |
| Registers stored to it | 9.5 % | 9.5 % | 8.9 % |
| Of these two, at the borders of units and loops | 4.7 % | 6.6 % | 5.8 % |
| Moves, as x86 overwrites an operand | 1.8 % | 1.7 % | 1.9 % |
| Flags | 4.2 % | 6.7 % | 8.7 % |
| Addresses that need an instruction | 1.9 % | 1.7 % | 1.9 % |
| Constants | 1.2 % | 0.4 % | 0.1 % |
| Calls and returns | 5.4 % | 6.2 % | 4.6 % |
| Other branches to a register | 5.7 % | 6.2 % | 1.4 % |
| Jumps between units and in them | 1.1 % | 2.1 % | 2.6 % |
| The rest | 5.4 % | 3.7 % | 4.5 % |
| x86 for each ARM instruction | 1.88 | 2.05 | 2.01 |

macOS's column is an estimate. 59,784 samples of the program counter on Zen 4 say how long each stretch of code between two branches took, its pages were translated again, and the time of a stretch is spread evenly over
its instructions: so one that waits for memory weighs more than it was run. The two others are exact. Each branch behind an ADRP and a load is counted
as one whose pointer still leads where it did. What stands out: registers in memory weigh most there, flags little, and ADRP is 8 % of all ARM instructions, nearly all of them in the stubs through which one library calls
another.

**Little of it is in loops.** Of the time in macOS's translated code from its start to the login, 10 % in programs and 17 % in the kernel, 7 of it waiting, is in innermost loops of 40 instructions or fewer. The rest is long straight code
with calls that comes round a few times, so what a unit does where it is entered and left weighs more than what a loop body has. By kind of loop, in per cent of all that time (the same samples, 2026-12-26):

| Innermost loops that | Programs | Kernel |
|---|--:|--:|
| load a byte at a time | 3.3 | 2.8 |
| move pairs of X registers | 0.4 | 1.4 |
| move pairs of Q registers | 0.3 | 0.4 |
| take the minimum or maximum over 16 bytes | 0.7 | 0.1 |
| zero by DC ZVA | 0.1 | 0.4 |

- *The loops of single bytes have no mistake in common.* Six of the longest-running have 1.3 to 2.3 x86 instructions for each of ARM. One of the kernel's keeps three of its registers in memory, and another saves the flags
  in every turn, as an ORR stands between SUBS and B.NE. Half of the time in these loops is on the load itself, 12 % (programs) and 21 % (kernel) on registers in memory, 2 and 6 % on flags.
- *Pairs of X registers that are only passed on are rare.* Of the programs' LDP of two X registers, 0.4 % are stored whole and read by nothing else; 83 % give a caller its registers back. The kernel has its loop for copying pages, 1 % of its time. Compilers copy with Q registers.
- *Native versions of library functions, by name, would bring little.* Copies, fills, comparisons, compression, hashes and pixels are 6 % of the time in translated code. If each ran like code for this CPU, 2 to 3 % would go, and half as much of all CPU time.

**Where the code lies is worth little.** Counting only runs with nobody on the core's other thread (2026-12-26): over 6 to 8 random placements of all units, the user cycles of `python` change by 1 %
on a 13th-generation Core and by 1.6 % on Zen 4, and those of `lua` by 0.6 % on Zen 4. Of the small loops, `interp` changes by 1 % on the Core CPUs and by 13 % on Zen 4 (more of its indirect jumps are
guessed wrong), and `deep` by up to 4 % on a Core Ultra 9 and 25 % on the 13th-generation Core. Differences of 10 to 30 % between equal code came from the core's second thread, so a comparison of
cycles leaves out runs in which that one took part.

What counts is how much of it there is: 10 % more cache lines of hot code cost `python` and `tcc` about 1 % of their cycles on a Core Ultra 9.

No single kind of waiting stands out beside them. Of the places for operations that a 13th-generation Core has in each cycle, by its own count in three of these programs (`cargo xtask speed --whole --slots`,
2026-12-26, the program's own code on the monitor against the native build, middle of two runs):

| Per cent of the places | awk, native | awk, ours | python, native | python, ours | sort, native | sort, ours |
|---|--:|--:|--:|--:|--:|--:|
| An operation that counts | 48 | 54 | 55 | 59 | 40 | 60 |
| One behind a wrong guess | 9.5 | 6.8 | 8.0 | 5.6 | 14 | 9.4 |
| None from the front end | 38 | 32 | 33 | 31 | 36 | 16 |
| None taken by the back end | 2.4 | 2.2 | 4.1 | 5.1 | 7.4 | 12 |
| Operations from the decoders, not the op cache | 27 | 57 | 40 | 66 | 12 | 14 |

So fewer instructions come first, those for registers in the vCPU among them: loads are 2.1 to 2.7 times the native build's and stores 2.3 to 4.1 times, but they hardly wait. The last row is open: why
the op cache holds less of our code. Other programs ran on the machine meanwhile, which moves both columns of a program, so only the difference between the two says something. Our column was taken
when the monitor still changed between the old forms of vector instructions and the VEX ones at each full way out, about 80 ns each on that CPU, and is to be taken again.

**What is left of the flags.** A save is three instructions, there because something overwrites EFLAGS before the next comparison, or because a call or a return leaves the unit, and hardly anybody reads
what it saves. Each executed save was followed to the next comparison through the whole program, and these are the points of all instructions that would go if nothing on the way overwrote EFLAGS. They are
upper bounds, as ways that meet have to agree on where the flags are.

| | awk | lua | python | sort | sqlite | tcc |
|---|--:|--:|--:|--:|--:|--:|
| All saves | 6.7 | 5.3 | 6.5 | 10.3 | 8.5 | 8.2 |
| In a unit, with moves, LEA and shifts that leave the flags alone, as now | 0.6 | 0.2 | 0.7 | 0.9 | 1.7 | 1.3 |
| and CBZ by JRCXZ | 1.0 | 0.6 | 1.7 | 2.7 | 3.9 | 2.7 |
| and through direct calls | 1.9 | 0.9 | 2.3 | 4.6 | 4.4 | 3.9 |
| and through returns | 2.8 | 2.2 | 4.2 | 7.1 | 6.0 | 5.5 |

AND, OR and XOR have no form that leaves the flags alone, which is most of what the last line lacks. **Through a direct call** every function would need a second way in, with the flags in EFLAGS. **Through a
return** the comparison behind the call would have to leave EFLAGS alone as well, for two instructions more at each call, which takes back most of the gain. Dropping flags at a return is out of the question: what a
return leads to is not known when it is translated, and some code does read them there. LLVM moves instructions that a program repeats into functions of their own, and one of these may end in `tst x0, #1`,
`ldr x30, [sp], #16` and `ret`, with `b.ne` behind the call. A trial that dropped them where no reader was in sight took 6 % of the instructions from `tcc` and `sqlite`, and `python` crashed (2026-12-26). Looking ahead
in the page for code that writes the flags first saves nothing more, as units reach that far by themselves.

**What was tried for calls and returns, and is not in.** Each of these passed the tests of units and ran fewer instructions than a call of 24 bytes and a return of 12, together nine instructions, and each
lost somewhere (2026-12-26, `dist`, Zen 4 and a Core Ultra 9, builds in turns). A call takes 21 bytes since: it writes X30 and pushes it from there, and drops the pair by an `add`:

- *The return compares X30 with the constant of the call's own `mov r64, imm64`*, 13 bytes before the host's return address: 15 bytes a call, six instructions. `wide` takes 3 % longer on Zen 4 and 1.8 % on the Core,
  and `deep` 8 % longer on Zen 4; six whole programs run 1.4 to 2.9 % fewer instructions in the same cycles, within 1.2 %. The constant is code that is read as data. In a run of `wide` on the Core, the loads that miss the
  first cache of data go from 5.2 to 20.3 million, and 15 million reads from the second cache are about the 235 million cycles that it takes longer. So no form that reads code as data is worth building for code that comes round rarely.
- *The code behind the call compares X30 with that constant, and RET is the host's alone*: 28 bytes a call. It had another form of the lookup table in it as well, whose entries are one address and whose code
  checks. `tcc` lost 1 to 3 % on the Core.
- *The pair is pushed from X30, and `ret 8` drops it*: 17 bytes a call. `ret 8` is predicted as well as `ret` on both, but a short function takes 2.4 cycles with it on the Core, for 1.4. `wide` on Zen 4: no difference.
- *A `pop` drops the pair*: 18 bytes a call, for a load more. `gzip` takes 0.3 % longer on the Core, and four other programs as long as with an `add` (105 rounds).
- *CBZ by JRCXZ where the flags then stay*: `sort` runs 1 % fewer instructions, and the cycles of five programs change by -1.2 to +4.5 %.

**Leaving out what nothing has gone to** was built and is not in: a unit ended before the target of a conditional branch that nothing had taken yet, took it in once something had, and was made anew with it at the next start.
User cycles against the same code without it (2026-12-26, `dist`, second and later starts, a Core Ultra 9, runs in turns):

| | python | tcc | sqlite | lua | awk | wide |
|---|--:|--:|--:|--:|--:|--:|
| Built so | -1.6 % | -3.3 % | -0.7 % | +1.0 % | 0.0 % | +0.9 % |
| Told beforehand what an earlier run had executed | -5.7 % | -4.5 % | -1.5 % | +1.5 % | +6.9 % | -0.3 % |
| The same, only in the pages with 95 % of what runs | -3.0 % | -3.9 % | -0.2 % | | | |
| Its first run without a file, against a first run without it | -2.3 % * | -0.4 % * | | +2.4 % | +4.3 % | +15 % |

\* On a Zen 4, less quiet.

The first run is made of more and smaller units, with registers stored and loaded where they meet, and python's file had 39 MiB instead of 28. On a machine with other work python seemed to gain 6 %, so only a quiet core counts.
For python the second line is not from denser code: in profiles, translated code took as long in all three. The runtime took less, as it read, checked and placed 18 MiB of units and not 28: about 12 % of the run instead of 16. So the
thing to make cheaper is a unit that comes from the file.

**The tables of `goto *table[n]`**, which hold whole addresses, were read as a switch's are, so that an interpreter's main loop is one unit in which registers stay and each jump goes straight to its code. It is not in. Many labels lie in
other pages of 16 KiB than the jump: Python's loop is longer than one, so it was done where at least half are in the page. User cycles against the same code without it, the middle of pairs that each have another layout of the units, with their number
(2026-12-26, `dist`):

| | python | lua | sqlite |
|---|--:|--:|--:|
| 13th-generation Core | -0.15 % (37) | -0.55 % (16) | -0.10 % (48) |
| Zen 4, with much other work | -3.1 % (15), -2.2 % (8) | +0.9 % (51) | 0.0 % (26) |

The form without that rule took 5 % longer in python and 2.4 % less in lua on Zen 4, in one layout each. What is less than 5 % needs many layouts. Nor do these jumps go wrong often: 0.04 to 0.11 in 1,000 instructions in these programs on Zen 4, about 1 % of their cycles.
A small interpreter whose every jump Zen 4 guesses wrong in place (11 million of them, in each of 24 layouts) is guessed right if the lookup is reached by one more jump, but that one costs python 1.4 % and lua 1.3 % on the Core.

**Calls and jumps to an address in a register at EL1** wait for the address in ring 0, as Linux's automatic IBRS holds in its guests too (`run-vm`'s example `jumps` measures it). By samples of cycles these branches and what follows them are 8 to 9 % of
what macOS's kernel takes, and guesses (interfaces.md, section 7) can win 5 to 8 % of it. Two ideas for the same lookups are not in:

- *A second lookup table for EL1 without gates*, for a vCPU that has found all of the kernel's run. A gate at a lookup is two instructions. It saved 1 to 3 cycles of 50 where 16 functions take turns, and nothing where 256 do, by the CPU's counters.
- *A new page of the kernel's code that takes no marks*, as it can be in the way of nobody. New pages were 9,313 of the asks in a start, 0.1 % of the time.

**What Zen 4 knows of the way to a jump.** Raw jumps on two Ryzen 7 8745H, 2026-12-27, the same numbers on both: at random one of two ways leads over the same further branches to a jump that must go where the way says. The two ways
differ in one bit of the address of one branch, or of where it leads. How often the jump was guessed right because of that:

| | Zen 4 | 13th-generation Core |
|---|--:|--:|
| Bit 2 or 3 of the address of the branch's last byte | 100 % | 97 to 100 % |
| Any other bit of it, from 4 on | 0 % (6 and 7 of a direct branch right in front: 100 %) | 100 %, bits 0 to 12 were tried |
| Any bit of where it leads, the jump's own target too | 0 % | not apart from the address |
| Behind so many further taken branches | 8, and nothing from 12 on | 33, the most tried |

A branch that is not taken takes no place. So on Zen 4 the CPU guesses by the last ten or so taken branches and two bits of each, for conditional branches by the same bits, though those also learn a long order by heart. That is why `interp` differs by its placement: it takes two
branches for each operation, and in a raw copy of its order 8 to 37 % of the jumps go wrong with nothing changed but places. For translated code it means: the common way falls through; a taken branch costs one of ten places beside its cycle; and one that ends
at the same place in 16 bytes in every unit tells the CPU nothing.

Ten free places are not cycles yet. An atomic that is not aligned to 16 bytes, most are not, jumps over a second test. With that test in cold code, so that the common way falls through, programs take 4 to 9 % fewer branches, and no fewer cycles: on two
Zen 4 `wide` +0.1 and +0.1 %, `objc` -0.6 and -0.1 %, a desktop's window code -0.3 and -1.0 %, its straight form -2.7 and +2.2 %; on a Core Ultra 9 -0.1, -0.1, +2.0 and +2.5 % (31 to 44 pairs each, quarters up to 10 % apart in the window's; 2026-12-27, `dist`). It is not in.

**Short jumps inside a unit** were chosen by a guess at how far their target is, as it isn't made yet when they are written; a unit whose guess was wrong was made a second time, with long ones. It is not in. (To shorten
them at the unit's end cost about 100 instructions for each ARM word, about 5 % of what the translator takes.) User cycles on a Core Ultra 9 against the same code without it, in pairs as above: `tcc` +0.4 %, `lua` -0.1 %, `sqlite` +0.5 %, `awk` +0.2 %,
`gzip` 0.0 %, 21 to 62 pairs each, and `sqlite` asked the second cache for 8 % more code, though there was less of it (2026-12-26, `dist`).

**The flags within a byte's reach** ([interfaces.md](interfaces.md), section 3; 1.4 to 2 % less code) were in before Zen 4 had said much. Measured again there with many layouts, still beside other work: `lua` +0.6 % (60 pairs, quarters at -0.6 and +2.5 %) and `python` +0.5 % (106 pairs,
-1.7 and +3.0 %), with as many instructions, and 1 % fewer mispredictions in both. That is no loss that these quarters let one see. The Core has -0.2 to -2.2 % in five programs.

**Units end where others of their page begin** ([interfaces.md](interfaces.md), section 5). What that saves in a first start of macOS 26 without a file, up to 60 s after ssh answers (2026-12-26, one start each, `counts`):

| | before | since |
|---|--:|--:|
| Units made | 306,019 | 325,425 |
| ARM words in them, in millions | 26.4 | 21.3 |
| Of the code, what an earlier unit of the page has too | 40.5 % | 22.5 % |
| Code and notes, in MB | 238 and 452 | 192 and 377 |

### Where macOS's programs wait, for M7

What the CPU's slots go to in translated code of EL0, six for each cycle: macOS 26 on 4 vCPUs from its first instruction over the login and some tools, middle of four starts, and two programs under
`run-user` beside their x86-64 builds. Counted by a Ryzen 7 8745H (Zen 4) with nothing else to do, 2026-12-26, translator of 6407b12a with X8 and X9 in registers for macOS.

| | macOS | tcc | tcc, x86-64 build | python | python, x86-64 build |
|---|--:|--:|--:|--:|--:|
| Instructions for each cycle | 2.05 | 2.81 | 2.40 | 3.28 | 3.25 |
| Slots with work that counts | 33 % | 46 % | 39 % | 53 % | 54 % |
| The front end has nothing | 31 % | 19 % | 21 % | 11 % | 14 % |
| The front end has too little | 9 % | 15 % | 18 % | 8 % | 13 % |
| The back end is full, mostly for loads | 22 % | 15 % | 13 % | 22 % | 12 % |
| Lines of code from L2, in 1,000 instructions | 16 | 20 | 7.1 | 8.4 | 3.4 |
| Lines of code from beyond L2 | 6.7 | 0.39 | 0.05 | 0.37 | 0.20 |
| Page walks for code, for data | 0.06, 0.15 | 0.01, 0.04 | 0, 0.06 | 0.02, 0.03 | 0, 0.04 |
| Branches guessed wrong, those through a register | 2.1, 0.23 | 1.8, 0.19 | 3.1, 0.57 | 0.9, 0.04 | 1.1, 0.07 |

**macOS's code is too large for the caches, and that is most of what sets it apart.** Half of the lines from beyond L2 are the same 1,430, and three quarters 5,360: code that is used all the time and falls out each time
others have run. They cost some 15 % of the cycles, by a fit over half seconds, which can't tell what the lines from L2 cost. For the same 59,784 samples as above our code takes 1.4 to 1.7 times
as many lines as ARM's, 26,700 against 18,000 in all and 200 against 140 in a quarter of a second, so at most 40 % of these misses are ours and the rest are macOS's own.
An ARM instruction takes 8.7 bytes, by how often each runs. To pack what runs without gaps, if one knew it, would save 40 % of the lines of a whole start, 17 % of the hottest half and none within a second. Smaller code
helps everywhere, so it comes first. Units at multiples of 16 and not 64 change the lines by 3 % at most.

### What programs pay in the kernel, for M7

Compiles live on fork, exec, page faults, pipes and small calls about files. One thing done many times, in nanoseconds each: the program for this machine's CPU on this machine, the same in an ordinary
virtual machine of it, and the ARM one in Linux with pages of 16 KiB on the monitor, all on one CPU but for the last row. By `cargo xtask speed --kernel` at f1605c79, 2026-12-26, the middle one of the
5 calmest of 20 turns, on a 13th-generation Core and a Zen 4 without other work. Rows with ° are at 4791e223 beside 5 % of other work, the least of the turns. The instructions are those that QEMU's
translator counts for one each, in either machine, with `-icount shift=0`. The two kernels are the same version, or near it, but not the same code, and this machine's own has more built in than either
and its CPU's mitigations on: so the ordinary machine is the quickest.

| | Core: here | Ordinary VM | On the monitor | Times the VM's | Zen 4: here | Ordinary VM | On the monitor | Times the VM's | ARM instructions | x86-64 instructions |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| A system call | 91 | 60 | 140 | 2.3 | 272 | 40 | 121 | 3.0 | 287 | 219 |
| A wake of nobody (futex) ° | 107 | 80 | 200 | 2.5 | - | - | - | - | 486 | 436 |
| `stat` ° | 275 | 210 | 450 | 2.1 | - | - | - | - | 1 616 | 1 809 |
| `open`, `close` ° | 525 | 299 | 872 | 2.9 | - | - | - | - | 2 716 | 2 360 |
| A signal to itself | 1 092 | 649 | 1 160 | 1.8 | 1 855 | 600 | 899 | 1.5 | 4 041 | 2 880 |
| A byte written to a file in memory ° | 182 | 148 | 374 | 2.5 | - | - | - | - | 1 286 | 1 155 |
| A byte read from it ° | 170 | 98 | 341 | 3.5 | - | - | - | - | 933 | 904 |
| A page of zeros read for the first time | 600 | 390 | 1 074 | 2.8 | 620 | 265 | 871 | 3.3 | 1 102 | 1 199 |
| 16 KiB mapped, written, unmapped | 2 029 | 1 399 | 4 923 | 3.5 | 3 406 | 1 149 | 4 019 | 3.5 | 10 216 | 14 640 * |
| A byte through a pipe and back, two processes | 2 635 | 1 200 | 7 692 | 6.4 | 4 374 | 1 194 | 5 691 | 4.8 | 6 890 | 6 465 |
| `fork`, exit, wait | 39 737 | 13 377 | 35 353 | 2.6 | 47 357 | 9 565 | 28 237 | 3.0 | 53 000 | 105 000 * |
| `fork`, `exec`, wait | 72 680 | 24 984 | 73 880 | 3.0 | 87 675 | 19 903 | 68 907 | 3.5 | 121 000 | 226 000 * |
| A timer set and taken back, two calls | 329 | 707 | 1 364 | 1.9 | 740 | 540 | 1 183 | 2.2 | - | - |
| An interrupt to another CPU, answered | 1 191 | 1 521 | 4 080 | 2.7 | 1 344 | 1 924 | 4 199 | 2.2 | - | - |

\* With copies or zeros by `rep`, of which each byte counts as an instruction.

The kernel's own work is the same: about as many instructions of ARM as of x86-64. What runs without a switch of programs takes 1.5 to 3.6 times as long as in the ordinary VM. The dearest are two
processes that take turns. For a round of `pipe` the monitor compares the code that programs share four times, about 0.8 us each (twice before 67ba040f, 3.2 times before 87a9e2ba: 4 604 ns a round on
the Zen 4 at 6565ff4a for 5 691 at f1605c79). Since 12e32dc4 there is no such comparison: with a build of it on trial, 029f0915, a round took 5 692 ns on the Core for 8 275 at 6565ff4a, beside other work. The monitor also
does the first `LDTR` or `STTR` after a switch by hand, once, 1 to 2 us. The test kernels have CONFIG_ARM64_TLB_RANGE, as distributions do and macOS has its like: one TLBI does for all pages of an
unmapping. Without it a page read for the first time took 2 109 ns for 1 461, and 1 MiB mapped, touched and unmapped 174 us for 129 (Zen 4, before faults had their short way).

**A small build runs at 95 % of native speed on a Zen 4 with one vCPU, and at 73 % with four compilers at a time.** `scripts/programs/src/build.sh` has the shell write 64 small C files and start a compiler for each, looks at
all of them again, and links them. Milliseconds on a CPU by `cargo xtask speed --whole`, the middle one of 5 turns with the least in brackets, on machines without other work; every output is the same as
on the host. Zen 4 at 2363727b, 2026-12-27; its x86-64 guest and the Core at f1605c79, 2026-12-26:

| | On the host | x86-64 guest | First start | Second start | Second, of the host's speed |
|---|--:|--:|--:|--:|--:|
| Zen 4, 1 vCPU | 103 (90) | 57 | 142 (140) | 107 (106) | 95 % |
| Zen 4, 4 vCPUs, 4 compilers at a time | 112 (108) | 76 | 266 (247) | 160 (152) | 73 % |
| 13th-generation Core, 1 vCPU | 110 | 84 | 411 | 295 | 38 % |
| 13th-generation Core, 4 vCPUs | 148 | 104 | 922 | 547 | 27 % |

The host's own times differ by 13 % from turn to turn on one vCPU, those of the VM by 2 %: by the least of each it is 85 %, and 71 % on four.

This is a build of 65 processes that live for 1.5 ms each, with a compiler of 700 KB. It says what processes cost, and little of a compiler that works on one file for a second.

What four at a time cost more than one, by `cargo xtask speed --where --whole` at 8dda9c57, the middle of four second starts on a Zen 4 with a load of 12 to 20 from other programs, 2026-12-27: all vCPUs together are awake
for 460 ms instead of 195. Waiting is 114 of the 265 more: 45 where Linux waits for another CPU, in 35,700 `WFE`s; 33 in 250 ARM interrupts to a vCPU that is asleep; 31 for the other vCPUs that a `TLBI` asks, 450 times; and 6 for
the monitor's locks. At 70 to 130 us for one of those interrupts or questions, most of that is a host that has given the CPU to somebody else. The kernel's code takes 48 more, and is entered 98,000 times instead of 38,000, for the most part behind those `WFE`s. The programs'
code takes 21 more for as many entries. On one vCPU translated code is 81 % of the time: 52 % the programs' and 29 % the kernel's.

### What the monitor takes of the time, for M7

The aim is a monitor that takes next to nothing. Per cent of the time awake, of all vCPUs together, that went to it and not to translated code: `cargo xtask speed --where --whole DIRECTORY` with its output in a file,
and `cargo xtask budget FILE`, which makes a table of every line for each start. At dc97ed0c, with the test kernel that has TLBIs by range, on a Zen 4 with a load of 35 to 45 from other programs, 2026-12-26, one turn.
Changes up to f1605c79 were compared with this one. A second turn 40 minutes later was within 2 points of the second start's share for each, and within 5 on 4 vCPUs, so one turn of a change shows no less than that.

| | First start | Second start | Linking | Lookups | Translating, and reading the file | TLBIs on units | Waiting for locks and vCPUs | Beside it: the kernel's code |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| awk over a text | 3.1 | 2.1 | 0.2 | 0.1 | 0.5 | 0.0 | 0.0 | 1.3 |
| gzip of a text | 2.8 | 1.7 | 0.3 | 0.1 | 0.4 | 0.0 | 0.0 | 0.9 |
| A Lua program | 4.5 | 3.6 | 0.7 | 0.2 | 0.8 | 0.0 | 0.0 | 1.5 |
| A Python program | 27.4 | 22.0 | 9.3 | 4.0 | 5.2 | 0.3 | 0.0 | 2.6 |
| SHA-256 | 3.1 | 2.0 | 0.4 | 0.2 | 0.1 | 0.0 | 0.0 | 3.7 |
| SHA-256 by the CPU's own instructions | 18.7 | 9.7 | 4.3 | 1.5 | 1.3 | 0.2 | 0.0 | 15.4 |
| SHA-3 | 3.2 | 1.8 | 0.4 | 0.2 | 0.1 | 0.0 | 0.0 | 2.4 |
| sort of a text | 3.7 | 2.7 | 0.5 | 0.1 | 0.5 | 0.0 | 0.0 | 3.0 |
| SQLite's speed test | 9.2 | 8.3 | 3.3 | 1.0 | 1.6 | 0.2 | 0.0 | 2.4 |
| A C compiler on a large file | 13.6 | 15.9 | 4.9 | 1.8 | 3.1 | 0.1 | 0.0 | 4.0 |
| The build, on 1 vCPU | 60.6 | 56.5 | 23.2 | 7.1 | 1.6 | 10.1 | 0.0 | 18.5 |
| The build, on 4 vCPUs | 74.8 | 78.4 | 16.0 | 5.2 | 2.2 | 3.8 | 34.9 | 11.8 |

The columns from "Linking" on are parts of the second start. Counting is in them: 17 to 20 ns each time that the reason changes and 15 to 17 ns for each part, up to 0.4 % of a program, 1.9 % of the build on one vCPU
and 0.8 % on 4. On 4 vCPUs a wait for the lock is 10 us long and one for other vCPUs 36 us, part of which is that others had the CPU.

macOS 26 on 4 vCPUs of a Zen 4, without a translation file, with an AMD card, from its start to a desktop that has nothing to do, by the monitor's own sums every 10 seconds, one start on the same day
at 84998379 with 05716334:

| | The monitor's | Linking | Lookups | Translating | TLBIs on units | Faults for our tables | Comparing at a switch | Waiting for locks, vCPUs | The kernel's code |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| Start | 43.7 | 4.4 | 5.2 | 7.9 | 3.5 | 6.1 | 1.6 | 5.9 | 22.6 |
| Apps opened and ended | 43.1 | 3.1 | 4.9 | 3.3 | 5.4 | 7.1 | 2.3 | 8.9 | 20.2 |
| Typing | 40.6 | 4.7 | 3.7 | 0.5 | 6.6 | 0.8 | 5.2 | 5.7 | 19.2 |
| Idle | 42.2 | 0.9 | 2.1 | 1.0 | 2.0 | 3.3 | 8.5 | 3.8 | 31.6 |
| The whole run | 43.4 | 3.6 | 5.0 | 4.8 | 4.8 | 6.6 | 2.2 | 7.8 | 20.9 |

The same start just before 05716334, by which a `TLBI` for one program leaves what others use, had 53.2 % in all, 54.1 % with the apps: waits for locks and for other vCPUs were 18 points of it.

**What was tried for the faults of our tables, and is not in.** A start of macOS 26 like that one, 330 s, each form once with every fault counted, on a loaded Zen 4, so the counts say more than the times
(2026-12-26). It has 3.47 million faults that only fill our tables. In 13 % a vCPU sees the page for the first time. Nearly all others fill what was there before and had not changed: 28 % after another program on the vCPU, as
each has tables of its own, 23 % after a `TLBI` for all vCPUs of that one page, 15 % after the program's tables were thrown away and 13 % after it had missed too many `TLBI`s to be told of each.

- *A fault fills the pages beside its own as well*, up to the eight whose entries lie in one line of ARM's table: 43 % fewer faults, 1.98 million. But each took 4.3 us and not 2.4, 8.4 s together both times. In a test
  program on plain memory a fill takes 780 cycles with seven neighbours and 425 without. Now a fault fills up to
  four, whose entries lie in two lines of our table, where nothing is yet: 45 % fewer faults by a later count, each 2 to 4 % dearer (`cargo xtask case fill`).
- *An entry that a `TLBI` for all vCPUs names stays if ARM's table still says the same*: 32 % fewer faults, 2.37 million. For that 56 million entries were read again, 0.9 million of which had changed, and a change of
  tables took 15.4 us and not 5.5.

What the translation file does for a start of macOS 26, on 1 vCPU of a Zen 4 that has a load of 11 to 23 from other programs, 4 GiB in the VM, and 6 GiB on the host for it and the file, 2026-12-26. Both forms have what a run made of a page as
one unit. Starts in turns, each build with its own file; the sums are from other runs, up to 60 s after ssh answers:

| | First start, to ssh | Second start, to ssh | Reading the file, of the time awake | Reads | Records a page | The file |
|---|--:|--:|--:|--:|--:|--:|
| Each MiB leaves for the file at once | 97 s | 146 and 148 s | 16.8 % | 368,528 of 51 us | 6.2 | 485 MB |
| 16 MiB stay back, and a page leaves when it has got nothing for longest | 121 s | 91 and 65 s | 1.2 % | 135,065 of 13 us | 2.7 | 380 MB |

Of the units that were placed only because their page was, 67 % ran by the end.

### What macOS's kernel asks of the CPU, for M4

From Apple's published kernel source and a count of the registers in macOS 27's kernel for virtual machines (`kernel.release.vmapple`), beside what Linux already uses. **Not in that kernel at all**, though
kernels for Apple's chips have them: guarded levels (GXF), SPRR and APRR, the KTRR and CTRR locks, the memory controller's (AMCC), Apple's interrupt controller with its IPI registers, and the performance
monitor. In M4 the log has a line for each register, word and call that nothing answers.

| Register or call | What it must do | State |
|---|---|---|
| `hvc` 0xC1000000 to 0xC1000006 and 0xC10000F0: the keys of signatures | Answer 0 and keep X1 to X3, or the kernel stops for good. About 30 000 calls in a billion instructions. Number 1 gives the first keys in X1 to X3 | Done. The keys are 0 |
| `hvc` 0x84000002 (CPU_OFF), 0xC4000003 (CPU_ON) | Switch vCPUs. At sleep each vCPU but the first goes off | Done |
| `hvc` 0xC400000E (SYSTEM_SUSPEND) | Sleep, then start at the address given. The kernel stops for good if refused | Done. QEMU is not told, so to it the machine is idle |
| `hvc` 0x8300FF01, 0x8300FF03, 0x8300FEFF, 0xC3000005, 0xC3000006 | Name the hypervisor and what it offers: the time since the host's start, its session, and a lock's waiter that sleeps until it is woken | The last one is there, for hosts with fewer CPUs than vCPUs: whoever has the lock, or the next turn at it, may have no CPU, and a waiter that sleeps gives one up. The kernel does without the others, and the log names each once |
| ICC_IAR0, EOIR0, BPR0, IGRPEN0 (_EL1); GICR_IGROUPR0, GICD_CTLR | The virtual timer, PPI 27, is in group 0 and comes as an FIQ. The kernel looks at CNTV_CTL first and at IAR0 after it, and may have stopped the timer when it writes EOIR0 | Done, in `gic` |
| ICC registers of group 1, SGIs | Devices' interrupts and those between vCPUs, by a driver that is not in the kernel's own file and so not in the count | Done as Arm's manual has them |
| CNTV_TVAL, CNTV_CTL | The only timer | Done |
| CNTP_CTL | Written, to keep the physical timer quiet | Done |
| CNTKCTL_EL1 | The clock for programs; an event for `wfe` every microsecond or so | Kept. `wfe` ends after a microsecond by itself, so no event is needed |
| ISR_EL1, `wfi` | Idle with interrupts masked, woken by one that waits | Done |
| SPSel, SP_EL0, SP_EL1 | The kernel runs on SP_EL0; SP_EL1 is for exceptions, whose vectors are then the first four | Done |
| ACTLR_EL1 | Read, changed and written back for each thread: x86's memory order, Apple's floating point | Reads 0, writes are dropped. AIDR_EL1 is 0, which says that there is none of it |
| S3_3_C15_\*, S3_4_C15_\*, S3_5_C15_\*, S3_6_C15_\* | Apple's own, 13 of them, each for a feature that an identification register would tell of | Undefined. macOS 26 to its desktop, under a CPU without them, touched none |
| S3_6_C15_C1_5, S3_4_C15_C2_7, TINDEX_EL0, TPIDR2_EL0, CNTVCTSS_EL0 | The same in the system's libraries, among them the way to write JIT code and a clock read that needs no barrier. They ask the kernel's page of features first | Undefined, as above |
| SVCR, SMCR_EL1, SMPRI_EL1, SVE and AMX instructions | Only if offered | Undefined. ID_AA64PFR0_EL1, PFR1 and SMFR0 say so |
| SCTLR_EL1, TCR_EL1 | All of its bits at once, among them some of extensions that this CPU lacks. The kernel doesn't check what stayed | Done: bits without a meaning stay as they are, and the log names them |
| TCR_EL1 at each switch between a program with pages of 16 KiB and one with 4 KiB | Give the low half the other page size | Right, but slow: that vCPU drops all of its x86 tables each time. A virtual machine hardly has programs of 4 KiB |
| APIAKey to APGAKey | Not touched: the calls above do it | Kept. No signature depends on them |
| TLBI by range, by address and by ASID, IS, OS and of one vCPU; AT S1E0 and S1E1; DC CISW, CIVAC and ZVA; IC IALLUIS and IVAU | As Arm's manual says | Done |
| DBGBVR, DBGBCR, DBGWVR, DBGWCR | As many as ID_AA64DFR0_EL1 says, for each thread that a debugger has set one in | Kept, without effect: section 6 |

**What has to be changed in Apple's kernel: nothing.** The firmware asks whether the calls for the keys of signatures are answered, and
then leaves the kernel as it is. Shown on 2026-12-26 by a start of macOS 26.6.2 with 2 vCPUs and no patches: after a login over ssh, all
10,145,792 words of the kernel's executable segments in memory were those of the kernel file on that disk, and each vCPU had made at least
65,536 such calls. Not covered: whether that file is as Apple shipped it, as a restore may have changed it (the third line below); the
kernel's data; and other versions of macOS. What else changes the kernel does so for somebody else's sake. Only Intel programs in the
guest would need one of these here too:

| Who changes it | What | Why, and why not here |
|---|---|---|
| Ambrosia, the firmware, where `hvc` with 0xC1000000 is refused | The kernel waits for ever where the hypervisor refuses a call for the keys of signatures: 19 places in the kernels from 14.6 to 27.2 become NOPs | Apple's Hypervisor framework and QEMU's translator refuse them. The monitor answers 0 |
| Ambrosia, in the same case | Code in the padding of the reset vector, which gives each vCPU the first one's keys | On those two a vCPU starts without them. In the monitor no signature depends on a key |
| A disk that the project's own tool restored | The certificates that the start's policy is checked against, six places, all data. And one branch, so that macOS can't replace that policy | Only Apple can sign the policy with Apple's key. A disk that Apple's Virtualization framework restored needs neither |
| The bundle for the desktop | The path of Rosetta's runtime, so that an Intel program is refused | The kernel uses a register of Apple's for such a program without asking whether it is there: section 7. This one the monitor would need as well, as it lacks the register |
| The bundle for KVM on an arm64 host | A store with write-back to the interrupt controller becomes a plain one | KVM can't do such a store for its guest. The monitor's own controller takes it |

**Beside them, on an arm64 host** (its own lane, which holds up nothing above):

| | Done when | Where it stands, 2026-12-26 |
|---|---|---|
| **A1 Programs** | Static programs built for Apple's CPUs, with signed returns, function pointers and data, LSE atomics and the other extensions, run in a process on a plain ARMv8.0 CPU. The recorded cases it covers equal the real chip's. Speed is told against the same programs built for ARMv8.0 | Passed on a Cortex-A72 with a program of nine small loops: 95 to 99 % for calls, a sort, a hash, a switch and a matrix, 70 to 84 % for objects, reference counts and atomics, 56 % for a dot product of bytes. Then busybox, Lua, SQLite, OpenSSL's hashes, a C compiler and CPython with their own tests, all with signed returns, and Lua, SQLite and the compiler also with every pointer signed: all right, at 85 to 100 % ([arm64-host.md](arm64-host.md), section 5) |
| **A2 A guest** | Under QEMU, in a virtual machine on that CPU, a Linux that needs 16 KiB pages, LSE and pointer authentication starts to a shell and runs those programs | Passed. It starts, passes its own tests on 1 and 4 vCPUs and runs the program of A1 within a few percent of its speed there, under an unchanged QEMU. All 42 runs of A1's signed programs are right there on 3 vCPUs, and so is a program with four threads. A 4 KiB Linux takes 0.15 s to its first program, 0.10 s in an ordinary virtual machine. How fast it runs programs beside such a machine: [arm64-host.md](arm64-host.md), section 1 |
| **A3 A kernel that signs** | A bare program whose EL1 signs its returns, its pointers to functions and the state it saves with keys of its own runs programs with a key each, is interrupted and moves them between vCPUs, and says what an Apple chip says | Passed: the bare program `keys` on 3 vCPUs. On the Apple chip it fails, as it has to, if the kernel's keys are not put back or a program runs with another's. The Linux of A2 signs its own returns and changes keys at each entry, exit and switch as well. Here a key is a stored word that no signature depends on, so this shows that a right kernel runs right, not that a wrong one is caught |
| **A4 16 bytes at once** | The [litmus tests](../crates/litmus) of 16 bytes loaded and stored at once pass on that CPU for a guest that is told that it has FEAT_LSE2, and what that costs is told for the ten loads | Passed: all eight programs of the litmus tests on 3 vCPUs, and `whole`, which says how such a store faults. It costs the ten loads 11 % of their time in the mean, from 1 % for gzip to 36 % for sha3 ([arm64-host.md](arm64-host.md), section 4). What stays open: section 7 |
| **A5 Much code** | A program whose code lies as macOS's shared library cache does, in pieces of 124 MiB with gaps of 1 to 4 MiB between them, runs right, and the time it loses for want of room for stubs is told | Passed: the bare program `pieces` is right and loses nothing against the same code with much room ([arm64-host.md](arm64-host.md), section 2). Not seen with several programs that share such a cache, nor with its 4.3 GiB: an hour of macOS needs some 800 MiB for the monitor by what was counted |

What is left to win there, as a share of the time on that CPU, counted by kind of trap on 2026-12-28. Nobody works on it, as each is small and only programs that start others or live on system calls would show it:

| | Starts and ends of a small program, 3.1 times an ordinary machine's | A pipe by 4 KiB, 1.5 times |
|---|---|---|
| First run of a page of code in a new program, 70 a start | 8 %. To map the pages around as well would win 4 to 5, less for signed programs, if finding out what a page needs cost next to nothing. As it is, it wins nothing | |
| Faults of the kernel's own accesses | 8 % | |
| Writes of the registers that name the page tables | 3 % | 7 %, of which only a part can go. How much isn't known |
| `ERET` and `SVC` | 4 % | 6 % |
| Two registers of the thread, written at each switch | | 3 %: a stub could do them |
| `TLBI` of an address space, and of a page | 3 % each | |

The rest of what these take longer isn't told apart.

Then, in any order: native versions of known hot functions, x86-64 apps run directly, Windows on Hyper-V. **Windows starts beside M4**, as only QEMU's side differs: its first step is the monitor printing
a line there.

### What the monitor takes of the host's memory, for M7

After macOS 26's login with a few apps it had about 1.9 GB in use on 27 December 2026: 750 MB of translated code, 700 MB of notes about it for 230,606 units, 256 MiB of x86 page tables, and the units at hand. The marks are 1.6 GB after
the login and ten apps, and 2.0 GB after an hour, by `Rss` as in [the monitor's README](../crates/monitor/README.md). Open, in this order:

1. **The VMM reserves by what the guest leaves over**: half of what the host has beyond the guest's RAM, at least 1 GiB and at most the 4,064 MiB that it is always now. The memory limit of its control group counts as the host's, if it has one. The
   monitor divides any size evenly between code and notes, and a suspended machine goes on in a monitor with more or with less.
2. **Memory goes back while the host is short of it.** Nothing does now: what the code cache drops stays the monitor's own, and the host can only swap it. A vCPU that waits for swapped code or page tables stands still for milliseconds. Linux tells a
   program of such pressure, so the VMM could ask the monitor for some MiB, a vCPU without work would drop the pages that slept for longest, and whole free pieces of 2 MiB would go back by `madvise`. Code first: there such pieces are
   common, and in the heap they are rare. It waits for an hour with ten apps on a host of 16 GB, which has to show that there is pressure at all.

### What it takes of the lab

- Everything but M5 runs without a GPU. M1 to M3 are short jobs: 2 to 4 CPUs, 1 to 4 GiB of memory, minutes.
- KVM on one Intel host and one Zen 4 host. macOS starts: 13 GiB and 5 CPUs each.
- The Mac for the recorder (minutes, once per change of the generator) and the bare machine tests.
- Timing runs hold a machine alone, one at each of M1, M3, M6 and M7.

## 5. What could sink it, and the cheapest test of each

| Risk | Why | Cheapest test | It would mean |
|---|---|---|---|
| **1. Page-table upkeep eats the gain** | macOS maps and drops pages all the time. Our x86 tables follow by faults | The prototype's page churn (M1), times counts of faults, drops and switches a second taken from a TCG start. No macOS needed | Below 25 %: fill ahead in batches, or patch macOS's table changes to tell us. Below TCG: stop |
| **2. Generated code is too slow** | 31 registers in 11, calls and returns, flags | The prototype's 13 programs (M1), with the spill counts | Bring the second round for hot code forward. Below 30 % in the middle after that: the target falls to about TCG's best cases and the plan is not worth its price |
| **3. Rare wrong state** | A fault, interrupt or page drop at one unlucky byte breaks macOS hours later | Force it: every memory access faults once, an interrupt at every host byte of a unit, drops from another vCPU in a loop. All in a process, before the first Linux start | Not a stop, but the reason M2 and the block comparison come before macOS |
| **4. The VM layer under us** | We use KVM in a way few do: own page tables churned, much time in ring 0, interrupts at high rates. Hyper-V may be slower still | The monitor under QEMU: time of a device exit, an interrupt, a sleep and wake, a CR3 load, on Intel, Zen 4 and the Windows PC. On Windows: measured, below | Move that piece into the monitor (most already are), or batch it |
| **5. macOS asks for something undocumented** | A register, a timing, a check that TCG happens to answer | Read which registers and instructions macOS 27's kernel uses (being counted), and log each one a TCG start meets. macOS 26 and 27 start under TCG with standard ARM only, so a list exists | Each is small. A real unknown blocks one release, not the plan |

**The order matters:** 1 and 2 decide whether we go on, and both are answered by the prototype within M1. 3 to 5 decide how long it takes.

### Risk 4 on Windows, measured

On 28 December 2026 one image of ring 0 ran under the Windows Hypervisor Platform (an i7-8700B of 2018, Windows 11, build 26300) and, byte for byte the same, under KVM (an i9-13900H of 2023, Linux 7.3). Each number is the middle of 300 to 2,000 rounds, in
microseconds. Windows has two: at the full clock, and after builds had heated the machine, whose clock was up to 30 % lower then. KVM's machine had other work beside. The CPUs are five years apart,
so times say nothing, and ratios say something from about three on.

| What | Windows | KVM | Ratio |
|---|---|---|---|
| `out` to the VMM and back | 4.1, 7.1 | 2.1 | 1.9 to 3.4 |
| A read of a device's page, done by the VMM | 4.8, 8.3 | 2.6 | 1.8 to 3.2 |
| `cpuid`, which the hypervisor answers | 0.37, 0.57 | 1.2 | below 1 |
| A page that is not mapped: the exit, and the VMM maps it | 29, 45 | 15 | 1.9 to 2.9 |
| **The first touch of 4 KiB that are mapped** | 9.9, 14 | 1.3, and 0.02 with large pages | **7.5 to 11** |
| The VMM interrupts a vCPU that runs | 1.4, 2.1 | 1.1 | 1.3 to 1.9 |
| A vCPU interrupts another that runs | 1.2, 1.8 | 1.2 | 1.0 to 1.5 |
| A write of the APIC's end of interrupt, command, deadline | 0.40, 0.61, 0.48 | 1.5, 0.9, 0.8 | below 1 |
| **A vCPU ends the `hlt` of another, after 100 us** | 20, 27 | 1.5 | **14 to 19** |
| The same after 2 ms | 54, 34 | 16 | 2.1 to 3.3 |
| **The timer ends a `hlt`, after 100 us: how late** | 18, 31 | 0.6 | **31 to 53** |
| The same after 2 ms | 29, 39 | 13 | 2.3 to 3.1 |
| CR3 with the flush, without it, `invlpg` | 0.06, 0.05, 0.07 | 0.07, 0.06, 0.07 | 0.9 |

`rdtsc`, CR3 and `invlpg` don't leave the machine on either. What is over three times KVM's, or missing:

1. **The first touch of the guest's RAM, 10 us for 4 KiB**, whether the host has the page already or not: some 20 s for 8 GiB. The platform can have a range ready before (`WHvAdviseGpaRange`, "populate"): 0.8 us a page and 0.08 us at the touch.
   QEMU does so for the main RAM on Windows, on a thread of its own. By its authors' measurement with an x86-64 macOS on up to 8 GiB: 167 ms a GiB for pages that the host has not got, and the first picture after 19 to 20 s instead of 23 to 25. To do for us: the same for
   the monitor's own memory, which is no part of that RAM: 1.9 GB after macOS's login are some 5 s of first touches, on the vCPUs, while a user waits.
2. **The end of a short sleep, 20 to 30 us.** By its defaults KVM watches for up to 200 us before it lets the CPU go, so there a sleep of 100 us is none. Nothing of that kind shows on Windows. The monitor watches itself before it halts, for as long as a sleep takes to end by its reckoning: 12 us at most where the
   CPU has no `umwait` for it (`patience::Own::watches`). That is less than a sleep costs here. To do: reckon with 30 us on this platform.
3. **CPUID does not say that the time-stamp counter has a constant rate**, and the monitor does not start without. The VMM can answer that leaf itself (`WHvPartitionPropertyCodeCpuidResultList`); tried, and then all 21 things are there that the monitor asks for. PCID, INVPCID and pages of 1 GiB are there too.
4. **No `mwait` and no performance counters by default.** The monitor uses neither but for `samples`. This CPU has no `umwait`; whether the platform passes it on where there is one is open.
5. **What the monitor has from KVM alone** (`x86::kvm_features`). On Windows CPUID names no hypervisor, so all of it is off, and what then holds is what holds on a KVM without it. The platform has a property for a hypervisor's features
   (`WHvPartitionPropertyCodeSyntheticProcessorFeaturesBanks`), which the VMM would have to set first; not tried. What stands there instead, by
   Microsoft's [specification for guests](https://learn.microsoft.com/en-us/virtualization/hyper-v-on-windows/tlfs/tlfs):

   | From KVM | On Windows |
   |---|---|
   | How long a vCPU had no CPU (stolen time) | A vCPU reads how long it has run itself, in 100 ns (`HV_X64_MSR_VP_RUNTIME`). What is missing to the clock, less its own sleeps, is the same. For another vCPU: nothing found |
   | The mark that a vCPU has no CPU now, by which a waiter naps, and a `dsb` doesn't wait for one that runs nothing | Nothing found. A waiter may tell the hypervisor that it has waited for long (`HvCallNotifyLongSpinWait`), which "allows the hypervisor to make better scheduling decisions" |
   | A vCPU that wakes another one, which has no CPU, hands its own CPU to it (`KVM_HC_SCHED_YIELD`). On a full host that is what a user feels most | Nothing found: none of the 28 calls in the specification's list names a vCPU to run. `HvCallNotifyLongSpinWait` takes only how long the caller has waited |
   | The host's watching before a sleep, switched off as the monitor watches itself | Nothing found, and by item 2 there is nothing to switch off |
   | The end of an interrupt told in memory, without an exit | The same: a bit in the page that a vCPU shares with the hypervisor ("EOI assist"), taken out by the same `btr`. The write that it saves takes 0.4 us here |

Not measured: many vCPUs on few CPUs, where the missing mark costs most; Zen; and Windows on Arm.

## 6. Known differences from an ARM CPU

Accepted for now. None is a wrong number under macOS or Linux.

| What | When | What a check would cost |
|---|---|---|
| An ordered access (LDAR, STLR, LDAPR and the like) is done, and not refused with an alignment fault | Its address is not aligned and it crosses 16 bytes. Its bytes are then not read or written at once | A test of the address at every such access |
| A store-exclusive succeeds though another CPU stored the same value anew since the load-exclusive | Nothing else was accessed between the two, so nobody can tell. With an access between them it fails, as on ARM ([interfaces.md](interfaces.md), "Exclusives") | Every pair done as those with an access between are: some microseconds |
| NZCV has an older value in what an exception saves | A load or store faults, or an interrupt comes, where every way on sets the flags before it reads them. The program itself cannot tell; a debugger or a crash report can | The flags saved at every load and store behind a comparison |
| FPSR already has the exceptions of the next instruction in what an interrupt saves | The interrupt comes between that instruction's operation and its end. It is started again and has the same exceptions | MXCSR saved before every operation |
| Underflow (UFC) is not told of | A product, a multiply-add of singles or doubles, or a conversion to a narrower format is rounded up to exactly the least normal number. ARM looks before rounding, x86 after | In independent chains on Zen 4, 0.04 ns on 0.21 for a multiply-add and 0.07 ns on 0.20 for a multiplication with an addition; on a 13th-generation Intel Core 0.33 on 0.50 and 0.27 on 0.39. EFLAGS are overwritten |
| Inexact (IXC) is told of too often | FPCR.FZ is set and a result is flushed to zero. x86 sets its flag before it traps | MXCSR saved before every operation |
| Input Denormal (IDC) is not told of | FPCR.FZ is set and a denormal operand meets a quiet NaN | A comparison of each operand with itself |
| A stack pointer that is no multiple of 16 raises no exception | A load or store goes through it, and SCTLR_EL1.SA or SA0 is set | A test of it at every such access |
| An access is done, and not refused with an alignment fault | Its address is not aligned, and it is to a device's memory, or the MMU is off, or SCTLR_EL1.A is set | A test of the address at every access; for a device's memory alone, nothing in units |
| DC ZVA and reads of CNTVCT_EL0 work in every program | A kernel keeps them from programs, by SCTLR_EL1.DZE or CNTKCTL_EL1. Linux and macOS don't | Nothing in units, but a set of its own for programs under such a kernel |
| Breakpoints, watchpoints and single steps do nothing; the log says so | A kernel turns them on | Units of one instruction while they are on: to be done, for debuggers in the guest |

FPCR's bits that trap exceptions read as zero, as the architecture allows, though Apple's CPUs have them. FEAT_AFP is not offered.

## 7. Beside the plan

- **QEMU's translator gets its cheap repairs now** (16 KiB page entries, no SVE, a cheap signature). They help users before M6, and it is the referee for this one.
- **The research report's options E, F and G** build on M6. F's first step, macOS 27's x86-64 kernel in one of our VMs, needs none of this and can be tried any time.
- **macOS on an ARMv8.0 host would meet torn pairs**, as Apple's CPUs store two X registers at once by STP (FEAT_LSE2), macOS counts on it, and a Cortex-A72 doesn't. A guest that is told that it has LSE2 now gets such stores done in one step
  ([arm64-host.md](arm64-host.md), section 4, with what it costs), but not those whose base register is SP or X29. Only those that matter can't be picked out: of 4 million STP of X registers in macOS 27's libraries that don't store to the stack, 87 stand behind the
  barrier that an atomic store has.
- **Intel programs in the guest, by Rosetta, need Apple's register S3_6_C15_C8_3.** The macOS kernel saves and loads it for each thread of
  such a program and does not ask first, so on a CPU without it the first one stops the kernel. Apple's published source doesn't name it. By
  measurement it holds two of Intel's flags that ARM has no place for, one of them parity: with the accesses taken out, parity reads 0 and a
  NaN compares equal to everything. To be done: find out how arithmetic sets it, then keep it and set it.
- **Pairs of NEON operations are not joined into operations of 256 bits.** A loop that does nothing but vector arithmetic stays near half of a native build that uses 256 bits: 49 % for the bench's `simd`, 27 % for its `matrix`, on Zen 4. Joining needs ARM registers that live in upper halves, and frames and maps that know of them. The estimate, not measured, is 85 % and 60 %. The real programs measured spend at most 0.1 % of their time in vector arithmetic, and copies already go by 32 bytes. What would change it: a profile of macOS with much time in such loops.
- **Whether any or all lanes of a comparison hold** (UMAXV and the like, FMOV, and a branch) stays as it is. VPMOVMSKB tells it, but as the registers have to have the result too, that takes no fewer instructions: 0.50 ns became 0.73 on Zen 4 for lanes of 16 bits, 0.62 became 0.66 for 32, and on Raptor Lake 0.74 became 0.92 and 0.85 became 0.86. Only where the next comparison waits for the result is it 10 to 15 % quicker.
- **Pairs of X registers that a loop only copies don't get vector registers for that time.** It makes such a loop 2 to 2.5 times as fast: a page of 4 KiB in L1 by a loop like the kernel's copy_page in 72 ns for 174 on a 13th-generation Core, 58 for 119 on a Core Ultra 9. But by samples on a Zen 4 a kernel's build has 1.4 % of its cycles in such loops, a fork 1.6 %, and a start of macOS and its programs 0.4 %, so at most 0.9 % is to be had, for two more kinds of place in every map. To hold them by 16 bytes in the vCPU, which needs no new kind, was 0.9 to 1.3 times as fast: such a loop waits for its stores there.
- **No 2 MiB pages in the shadow tables to make programs faster.** Page walks take 0.2 to 3.7 % of a program's cycles on the monitor (awk 0.2, python 0.8, sort 3.7, SQLite 0.5, a C compiler 0.9), against 0.2 to 4.6 % for the same programs natively (0.2, 1.1, 4.6, 0.5, 0.7) and 0.3 to 5.6 % in an x86-64 guest. Counted by a 13th-generation Core on 2026-12-26 with `cargo xtask speed --whole --memory`: loads, stores and code together, of the program's own code. macOS's programs, on a Zen 4, have 0.15 walks for data in 1,000 instructions, which take 490 cycles: 5 % would be 160 cycles for each walk. What would change it: that share for a program under macOS.
- **macOS gets 8 vCPUs**, and 4 on a host with 8 threads or fewer. With 8 the desktop came 22.5 s after QEMU's start, with 4 after 32.4 s. A menu took 98 ms from the press to the picture with either, and programs opened equally fast: a click's work is mostly on one thread. In minutes 3 to 6 after the start, when macOS still works by itself, all vCPUs together took 24 % of one core with 8 and 19.5 % with 4 (macOS 26 with 4 GiB, a Zen 4 with 16 threads and nothing else to do, disk image in memory, one start each, 2026-12-27).
- **The guest's RAM is put into 2 MiB pages before the start** (QEMU's `prealloc=on`, with a thread for each CPU of the host; reims-ctl does it for its machines). 8 GiB took 0.32 and 0.33 s on a 13th-generation Core and 0.60 s on a Zen 4 (2026-12-28), and a laptop took 5.3 and 6.5 s for 16 GiB (reims-vgpu's measurement, 2026-11-08). Without it a vCPU makes each piece at its first touch, holds QEMU's memory lock for that, and the others wait: up to 1.8 s at a time there. With 4 threads, on a Zen 4 whose memory was in pieces, 4 GiB took 8 to 16 s (2026-12-26), so a PC with little free memory pays for it. What would change it: taking the memory beside the rest of the start, before the first vCPU runs.
- **Translated code has 2 MiB pages where the host has them**, and nothing more is done for it. The monitor maps it so, and QEMU asks the host for them ([how a host gives them](../crates/monitor/README.md#large-pages-of-the-host)). On a machine with nothing else to do all of it was in such pages, with 0.06 walks for code in 1,000 instructions. On one with 13 to 30 runnable threads a third of it was, with 1.2 walks, which cost less than 2 % of the cycles of macOS's programs (a fit over half seconds, Zen 4, 2026-12-26).
