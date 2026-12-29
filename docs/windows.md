# Windows

Rootstock's virtual machine on Windows is one of the Windows Hypervisor Platform, in KVM's place. The monitor is the same file on both. This page says what runs there, and what a
start of macOS would need. How long things take there: [measurements.md](measurements.md), "KVM and the Windows Hypervisor Platform".

## What runs

The monitor's own tests (`crates/run-vm/tests/machinery.rs`), 18 of them, passed on 29 December 2026 in one run, on an i7-8700B with 12 threads and Windows 11, build 26300. Among them:

- Hello, faults, interrupts and the end on 1, 2, 4 and 16 vCPUs. The day before they took 1.7, 3.8, 4.3 and 15.7 s, beside other work.
- Machines that end with a message: a stack that runs over, a fault while a fault is handled, an interrupt in another's handler, a wild pointer of the ARM kernel. And one that never ends is stopped.
- A vCPU of the monitor's own beside busy ones, a debugger that looks at the registers, and small ARM systems that change their page tables and their own code.

Of the ARM programs of `bare`, the two for interrupts and for exclusive accesses between vCPUs, `interrupts-smp` and `exclusives`, saw there what they see on an Apple chip.

There is one Windows PC to test on, with an Intel CPU and Intel's graphics. Nothing was tried on AMD's CPUs, or with a card of AMD's or NVIDIA's.

Not run there yet: the other programs of `bare`. The starter can't start Linux. Two tests of the first file are left out, as they need a Linux host.

[`run-vm`](../crates/run-vm/README.md) starts it, by a program of its own and without QEMU. A user has to switch on Windows' feature "Windows Hypervisor Platform" once, as an administrator, and restart.

| What the monitor is promised | On KVM | On Windows |
|---|---|---|
| vCPUs numbered 0, 1, 2, each with a local APIC in x2APIC mode | `KVM_CREATE_VCPU`, `KVM_CAP_SPLIT_IRQCHIP` | `WHvCreateVirtualProcessor`, `LocalApicEmulationMode` |
| All but the first wait until one starts them | `KVM_SET_MP_STATE` | The register `InternalActivityState`, set to 0 |
| Memory | `KVM_SET_USER_MEMORY_REGION` | `WHvMapGpaRange` |
| CPUID | The VMM gives the whole list | The platform gives it, and the VMM replaces one leaf: 0x80000007, which doesn't say there that the clock has a constant rate |
| The clock's rate | `KVM_GET_TSC_KHZ` | `ProcessorClockFrequency` |
| A call, by `out` to a port | An exit behind the instruction | An exit before it, and the VMM moves `rip` on |
| An access to a device, by a `mov` | An exit with the address, the size and the value. KVM ends the instruction | An exit with the address and the instruction's bytes. The VMM decodes the `mov` and ends it. `abi` promises which forms there are |
| An interrupt from the VMM | `KVM_SIGNAL_MSI` | `WHvRequestInterrupt` |
| A vCPU stops when the VMM wants it to | A signal to its thread | `WHvCancelRunVirtualProcessor`, again and again until it has stopped. A call between two runs ends the next one at once, and several calls end only one, by a test: the documentation doesn't say it |
| Whether `mwait` stays in the machine | `Boot::mwait_leaves` is 0 if KVM allows it | It is 1, so the monitor uses none |

What the monitor takes from KVM alone, as the time that a vCPU was without a CPU, CPUID doesn't offer there, and the monitor does without.

## What a start of macOS would need

Nothing in the monitor, as far as these tests show, and all of it in the VMM: the accelerator in QEMU, which has 3,200 lines for Linux. The first number is what its part has today, the last a guess for Windows.

| Part | On Linux | On Windows | Size |
|---|---|---|---|
| Devices | QEMU's. The accelerator hands each access on | The same ones. New is to decode the `mov`, as `run-vm` does | Small: 100 lines |
| vCPUs | 700 lines: start, CPUID, run loop, calls, threads, stopping | The table above once more, in C | Middle: 500 lines |
| Interrupts | 150 lines: a bit in the page that the VMM shares with the monitor, and `KVM_SIGNAL_MSI` | Another call for the second half | Small: 20 lines |
| Memory | 270 lines: ranges, some of them read-only, and a doorbell by which the monitor calls without an exit | Ranges and read-only ones are there too. The platform's doorbells are for addresses in memory and not for ports, so that call is an exit, or `abi` gets a second way. While a range is mapped or unmapped, accesses to it come out, some of them as if it were mapped, and the VMM lets the vCPU make them again. In a trial where three vCPUs and a thread of the host wrote to such a range, no write was lost | Small: 200 lines |
| Speed of memory | 250 lines: large pages, and how much the host can spare | The first touch of 4 KiB takes 10 to 20 µs, so a thread has to have the memory ready before: `WHvAdviseGpaRange` takes 167 ms for 1 GiB. Expect no large pages: Windows gave none by itself, asked in six ways, and by request they need a right that an ordinary user doesn't have. On Linux, a login of macOS took 36.3 vCPU-seconds with 31 % of its memory in large pages and 33.0 with all of it, one start each on a Zen 4 | Middle: 200 lines |
| Translation file | 860 lines: reads that tell whether the host has the bytes in memory already (`preadv2`), holes (`fallocate`), eventfds | Reads that end later by themselves, a sparse file, and another way to tell quick reads from slow ones. macOS starts without the file, and each start then translates anew | Large: 900 lines, and not for a first start |
| Suspending | 500 lines: registers and the APIC by some 20 calls of KVM | Other calls for the same | Middle: 400 lines, and not for a first start |
| GPU | A device of QEMU | The card's own memory can be mapped for the guest, and the driver can import the guest's. In both ways a buffer went back and forth without a wrong word. But an import writes the first byte of each page back, so a write to it at that moment is lost, by Vulkan and by Direct3D 12: the vCPUs have to be stopped for the driver's call. Known gap: a write by one of QEMU's own threads to such a byte, as of a disk read, can still be lost | Not known |

A first start would be the first four rows, some 800 lines. How fast it then feels depends on the fifth, and on what [measurements.md](measurements.md) says of short sleeps: they end 20 to 30 µs late there.
