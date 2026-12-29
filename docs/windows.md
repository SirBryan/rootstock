# Windows

Rootstock's virtual machine on Windows is one of the Windows Hypervisor Platform, in KVM's place. The monitor is the same file on both. This page says what runs there, and what a
start of macOS would need. How long things take there: [measurements.md](measurements.md), "KVM and the Windows Hypervisor Platform".

## What runs

Ten of the monitor's own tests (`crates/run-vm/tests/machinery.rs`) passed on 28 December 2026, once each, on an i7-8700B with 12 threads and Windows 11, build 26300:

- Hello, faults, interrupts and the end on 1, 2, 4 and 16 vCPUs. They took 1.7, 3.8, 4.3 and 15.7 s.
- Machines that end with a message: a stack that runs over, a fault while a fault is handled, an interrupt in another's handler, a wild pointer of the ARM kernel. And one that never ends is stopped.
- A vCPU of the monitor's own beside busy ones, a debugger that looks at the registers, and a small ARM system that switches itself off.

There is one Windows PC to test on, with an Intel CPU and Intel's graphics. Nothing was tried on AMD's CPUs, or with a card of AMD's or NVIDIA's.

Not run there yet: the rest of that file, and the ARM programs of `bare`, for which the starter is ready. It can't start Linux. Two things of the first file are left out, as they need a Linux host.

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
| A vCPU stops when the VMM wants it to | A signal to its thread | `WHvCancelRunVirtualProcessor`, again and again until it has stopped, as nothing says what a call between two runs does |
| Whether `mwait` stays in the machine | `Boot::mwait_leaves` is 0 if KVM allows it | It is 1, so the monitor uses none |

What the monitor takes from KVM alone, as the time that a vCPU was without a CPU, CPUID doesn't offer there, and the monitor does without.

## What a start of macOS would need

Nothing in the monitor, as far as these tests show, and all of it in the VMM: the accelerator in QEMU, which has 3,200 lines for Linux. The first number is what its part has today, the last a guess for Windows.

| Part | On Linux | On Windows | Size |
|---|---|---|---|
| Devices | QEMU's. The accelerator hands each access on | The same ones. New is to decode the `mov`, as `run-vm` does | Small: 100 lines |
| vCPUs | 700 lines: start, CPUID, run loop, calls, threads, stopping | The table above once more, in C | Middle: 500 lines |
| Interrupts | 150 lines: a bit in the page that the VMM shares with the monitor, and `KVM_SIGNAL_MSI` | Another call for the second half | Small: 20 lines |
| Memory | 270 lines: ranges, some of them read-only, and a doorbell by which the monitor calls without an exit | Ranges and read-only ones are there too. The platform's doorbells are for addresses in memory and not for ports, so that call is an exit, or `abi` gets a second way. Not tried: ranges that change while vCPUs run | Small: 200 lines |
| Speed of memory | 250 lines: large pages, and how much the host can spare | The first touch of 4 KiB takes 10 µs, so a thread has to have the memory ready before. Large pages by request need a right that an ordinary user doesn't have. Not known: whether Windows gives them by itself, and what 4 KiB cost | Middle: 200 lines and a measurement |
| Translation file | 860 lines: reads that tell whether the host has the bytes in memory already (`preadv2`), holes (`fallocate`), eventfds | Reads that end later by themselves, a sparse file, and another way to tell quick reads from slow ones. macOS starts without the file, and each start then translates anew | Large: 900 lines, and not for a first start |
| Suspending | 500 lines: registers and the APIC by some 20 calls of KVM | Other calls for the same | Middle: 400 lines, and not for a first start |
| GPU | A device of QEMU | Not looked at: how it would share the guest's memory | Not known |

A first start would be the first four rows, some 800 lines. How fast it then feels depends on the fifth, and on what [measurements.md](measurements.md) says of short sleeps: they end 20 to 30 µs late there.
