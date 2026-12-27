//! The x86-64 program: a PC's first instructions up to 64-bit code, its interrupt, and the same reads as on ARM.
use core::arch::{asm, global_asm};
use core::cell::Cell;
use core::fmt::{self, Write};

use disk::Machine;
use disk::measure::{Times, all};
use disk::pci::find;
use disk::virtio::Disk;

/// Places in the memory, below 1 MiB for the CPU and the program and above it for the driver. The stack ends at the last one here.
const VECTORS: u64 = 0x3000;
const COUNT: u64 = 0x5000;
const STACK: u64 = 0x8_0000;
const SAMPLES: u64 = 0x10_0000;
const DRIVER: u64 = 0x100_0000;
/// Free addresses between the memory and the devices that a PC always has.
const WINDOW: u64 = 0xe000_0000;
const LOCAL_CONTROLLER: u64 = 0xfee0_0000;
const VECTOR: u8 = 0x40;
const SERIAL: u16 = 0x3f8;
/// QEMU's `isa-debug-exit`.
const END: u16 = 0x501;

global_asm!(
    ".section .reset, \"ax\"",
    ".code16",
    ".global reset",
    "reset:",
    "jmp begin16",
    ".balign 16",
    ".section .start, \"ax\"",
    "begin16:",
    "cli",
    "lgdtd cs:[table - 0xffff0000]",
    "mov eax, cr0",
    "or eax, 1",
    "mov cr0, eax",
    // A far jump to 32-bit code.
    ".byte 0x66, 0xea",
    ".long begin32",
    ".word 8",
    ".balign 8",
    "segments:",
    ".quad 0, 0x00cf9b000000ffff, 0x00cf93000000ffff, 0x00af9b000000ffff",
    "table:",
    ".word 31",
    ".long segments",
    ".code32",
    "begin32:",
    "mov ax, 16",
    "mov ds, ax",
    "mov es, ax",
    "mov ss, ax",
    "xor eax, eax",
    "mov edi, 0x1000",
    "mov ecx, 0x1400",
    "cld",
    "rep stosd",
    // The first 4 GiB as they are, by pages of 1 GiB.
    "mov dword ptr [0x1000], 0x2003",
    "mov dword ptr [0x2000], 0x00000083",
    "mov dword ptr [0x2008], 0x40000083",
    "mov dword ptr [0x2010], 0x80000083",
    "mov dword ptr [0x2018], 0xc0000083",
    "mov eax, cr4",
    "or eax, 0x20",
    "mov cr4, eax",
    "mov eax, 0x1000",
    "mov cr3, eax",
    "mov ecx, 0xc0000080",
    "rdmsr",
    "or eax, 0x100",
    "wrmsr",
    "mov eax, cr0",
    "or eax, 0x80000000",
    "mov cr0, eax",
    ".byte 0xea",
    ".long begin64",
    ".word 24",
    ".code64",
    "begin64:",
    "mov esp, {stack}",
    "xor ebp, ebp",
    "call {main}",
    "2: hlt",
    "jmp 2b",
    ".global came",
    "came:",
    "push rax",
    "push rcx",
    "push rdx",
    "lock inc dword ptr [{count}]",
    // Its end, to the CPU's own controller.
    "mov ecx, 0x80b",
    "xor eax, eax",
    "xor edx, edx",
    "wrmsr",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "iretq",
    stack = const STACK,
    count = const COUNT,
    main = sym main,
);
unsafe extern "C" {
    fn came();
}

fn send(port: u16, value: u32) {
    // SAFETY: a device's port of this machine, which has no other program.
    unsafe { asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack)) };
}

fn send_byte(port: u16, value: u8) {
    // SAFETY: as above.
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack)) };
}

fn receive(port: u16) -> u32 {
    let value: u32;
    // SAFETY: as above.
    unsafe { asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack)) };
    value
}

fn set_register(number: u32, value: u64) {
    // SAFETY: a register of the interrupt controller's, set as its program wants it.
    unsafe {
        asm!("wrmsr", in("ecx") number, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nostack))
    };
}

struct Serial;

impl Write for Serial {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for byte in text.bytes() {
            send_byte(SERIAL, byte);
        }
        Ok(())
    }
}

struct Pc {
    /// How many interrupts were seen.
    seen: Cell<u32>,
}

impl Pc {
    fn new() -> Pc {
        let handler = came as *const () as u64;
        let gate = [
            handler & 0xffff | 24 << 16 | 0x8e00 << 32 | (handler >> 16 & 0xffff) << 48,
            handler >> 32,
        ];
        for (n, half) in gate.into_iter().enumerate() {
            let at = VECTORS + 16 * u64::from(VECTOR) + 8 * n as u64;
            // SAFETY: the place of the table of vectors.
            unsafe { (at as *mut u64).write_volatile(half) };
        }
        let table: [u16; 5] = [0xfff, VECTORS as u16, (VECTORS >> 16) as u16, 0, 0];
        // SAFETY: the table is there, and stays.
        unsafe { asm!("lidt [{}]", in(reg) &raw const table, options(nostack)) };
        // The local controller by registers of the CPU, and switched on.
        set_register(0x1b, LOCAL_CONTROLLER | 1 << 11 | 1 << 10 | 1 << 8);
        set_register(0x80f, 0x1ff);
        // SAFETY: the one interrupt has its handler.
        unsafe { asm!("sti", options(nostack)) };
        Pc { seen: Cell::new(0) }
    }

    fn at(device: u32, register: u32) {
        send(0xcf8, 1 << 31 | device << 11 | register);
    }

    fn count() -> u32 {
        // SAFETY: the handler's count.
        unsafe { (COUNT as *const u32).read_volatile() }
    }
}

impl Machine for Pc {
    fn config(&self, device: u32, register: u32) -> u32 {
        Pc::at(device, register);
        receive(0xcfc)
    }
    fn configure(&self, device: u32, register: u32, value: u32) {
        Pc::at(device, register);
        send(0xcfc, value);
    }
    fn reach(&self, physical: u64) -> *mut u8 {
        physical as *mut u8
    }
    fn window(&self) -> u64 {
        WINDOW
    }
    fn message(&self) -> (u64, u32) {
        (LOCAL_CONTROLLER, u32::from(VECTOR))
    }
    fn now(&self) -> u64 {
        let (low, high): (u32, u32);
        // SAFETY: only reads the counter, behind what came before.
        unsafe { asm!("lfence", "rdtsc", out("eax") low, out("edx") high, options(nostack)) };
        u64::from(high) << 32 | u64::from(low)
    }
    fn barrier(&self) {
        // SAFETY: only waits.
        unsafe { asm!("mfence", options(nostack)) };
    }
    fn interrupted(&self) -> bool {
        let count = Pc::count();
        self.seen.replace(count) != count
    }
    fn sleep(&self) {
        // SAFETY: no interrupt between the look and the `hlt`, which the `sti` before it lets in only then.
        unsafe { asm!("cli", options(nostack)) };
        while Pc::count() == self.seen.get() {
            // SAFETY: as above.
            unsafe { asm!("sti", "hlt", "cli", options(nostack)) };
        }
        self.seen.set(Pc::count());
        // SAFETY: as it was.
        unsafe { asm!("sti", options(nostack)) };
    }
}

/// Of the counter, if KVM says it.
fn hertz() -> u64 {
    let leaf = |n| core::arch::x86_64::__cpuid(n).eax;
    if leaf(0x4000_0000) < 0x4000_0010 {
        0
    } else {
        u64::from(leaf(0x4000_0010)) * 1000
    }
}

extern "C" fn main() {
    let pc = Pc::new();
    let mut out = Serial;
    match find(&pc).and_then(|places| Disk::new(&pc, places, DRIVER)) {
        Some(mut disk) => {
            let _ = writeln!(
                out,
                "{} MiB, {} ticks a second",
                disk.sectors >> 11,
                hertz()
            );
            // SAFETY: memory that nothing else is in, of zeros and large enough.
            let times = unsafe { &mut *(SAMPLES as *mut Times) };
            if let Err(trouble) = all(&mut disk, times, &mut out) {
                let _ = writeln!(out, "{trouble}");
            }
        }
        None => {
            let _ = writeln!(out, "there is no disk that can do what macOS's does");
        }
    }
    send(END, 0);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let _ = writeln!(Serial, "the program itself failed: {info}");
    send(END, 1);
    loop {}
}
