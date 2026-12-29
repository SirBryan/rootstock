# Windows

Rootstock's virtual machine on Windows is one of the Windows Hypervisor Platform, in KVM's place. The monitor is the same file on both. This page says what runs there, and what is
missing for a release: Windows is not supported yet. How long things take there: [measurements.md](measurements.md), "KVM and the Windows Hypervisor Platform".

## What runs

All of it on one PC, on 29 December 2026: an i7-8700B with 12 threads, Intel's UHD 630 and Windows 11, build 26300. Nothing was tried on AMD's CPUs, or with a card of AMD's or NVIDIA's.

- **macOS 27.3**, four starts under QEMU, with the graphics device of Reims vGPU: to the desktop, TextEdit opened, and shut down in order. One of them opened Safari, Calculator, System Settings, Maps and Notes as well. ssh answered after 39 to 90 s, beside other
  work. No translated code was kept from an earlier start.
- **Linux** 6.18 with 16 KiB pages under QEMU, to a shell that answers, with 1 and 4 vCPUs.
- **The monitor's own tests** (`crates/run-vm/tests/machinery.rs`), 18 of them. Two are left out, as they need a Linux host.
- **All 42 ARM programs of `bare`** saw there what they see on an Apple chip. This CPU has no SHA instructions, as no other of our x86-64 hosts.

QEMU's accelerator for Windows is a file beside the one for Linux, and not published yet. The last two run by [`run-vm`](../crates/run-vm/README.md), a program of its own without QEMU, which can't start Linux there. A user has to switch on Windows' feature
"Windows Hypervisor Platform" once, as an administrator, and restart.

**Known gap: a write can be lost while a program hands its own memory to the graphics card.** Windows writes the first byte of each 4 KiB page back as the driver imports the page, so a write to that byte by another thread, or by QEMU, in that moment is gone.
It happens in a test that is made for it, by Vulkan and by Direct3D 12. No program in macOS has shown it. The card's own memory, which the guest gets mapped, isn't imported.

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

## What is missing

The monitor needed no change. The accelerator has 1,800 lines, and the one for Linux 4,400. This is what differs, and what isn't written yet; its sizes are guesses.

| Part | On Linux | On Windows | Still to do |
|---|---|---|---|
| Devices | QEMU's. The accelerator hands each access on | The same ones. It decodes the `mov` by itself | Nothing |
| vCPUs, interrupts | Start, CPUID, run loop, calls, threads, stopping | The table above, in C | Nothing |
| Memory | Ranges, some of them read-only, and a doorbell by which the monitor calls without an exit | Ranges and read-only ones. While one is mapped or unmapped, accesses to it come out, some of them as if it were mapped, and the vCPU makes them again. In a trial where three vCPUs and a thread of the host wrote to such a range, no write was lost. The platform's doorbells are for addresses in memory and not for ports, so that call is an exit | Nothing |
| The monitor's memory | Linux gives it as it is touched | Windows counts it as it is committed: 64 MiB at a time, when the monitor first comes there | Nothing |
| Speed of memory | Large pages, and how much the host can spare | The first touch of 4 KiB takes 10 to 20 µs, so a thread has to have the memory ready before: `WHvAdviseGpaRange` takes 167 ms for 1 GiB. Expect no large pages: Windows gave none by itself, asked in six ways, and by request they need a right that an ordinary user doesn't have. On Linux, a login of macOS took 36.3 vCPU-seconds with 31 % of its memory in large pages and 33.0 with all of it, one start each on a Zen 4 | Small: 100 lines |
| Translation file | Reads that tell whether the host has the bytes in memory already (`preadv2`), holes (`fallocate`), eventfds | Reads that end later by themselves, a sparse file, and another way to tell quick reads from slow ones. Until then each start translates anew | Large: 900 lines |
| Suspending | Registers and the APIC by some 20 calls of KVM | Other calls for the same | Middle: 400 lines |

How fast it feels has not been looked at. [measurements.md](measurements.md) says that short sleeps end 20 to 30 µs late there.
