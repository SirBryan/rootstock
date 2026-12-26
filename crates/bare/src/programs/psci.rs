//! PSCI by `hvc`: what is there, and vCPUs switched on and off. The answers are those of Arm's
//! specification (DEN 0022), version 1.x.
//!
//! **Choices.** Which vCPU numbers there are is the machine's: here 0 to 3, each its own affinity 0.
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::psci::{AFFINITY_INFO, CPU_ON, call, cpu_off};
use crate::start::{Started, other_start};

/// How each vCPU found itself as it started, with its number; 0 before.
static SAID: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// How often each may go on.
static GO: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The answer as the specification writes it.
fn signed(answer: u64) -> i32 {
    answer as i32
}

pub(crate) fn run() {
    let version = call(0x8400_0000, [0; 3]);
    say!("version: {}.x", version >> 16);
    say!("# version: {version:x}");
    for function in [
        0x8400_0002,
        CPU_ON,
        AFFINITY_INFO,
        0x8400_0008,
        0x8400_0009,
        0x8400_00ff,
    ] {
        say!(
            "features of {function:x}: {}",
            signed(call(0x8400_000a, [function, 0, 0]))
        );
    }
    say!("no such function: {}", signed(call(0x8400_00ff, [0; 3])));
    let info = |cpu| signed(call(AFFINITY_INFO, [cpu, 0, 0]));
    say!(
        "affinity info of 0 1 2 3 9: {} {} {} {} {}",
        info(0),
        info(1),
        info(2),
        info(3),
        info(9)
    );
    let start = other_start as *const () as u64;
    say!("cpu on, 0: {}", signed(call(CPU_ON, [0, start, 0])));
    say!("cpu on, 9: {}", signed(call(CPU_ON, [9, start, 0])));
    say!("cpu on, 1: {}", signed(call(CPU_ON, [1, start, 1])));
    wait(1);
    say!("cpu on, 1 again: {}", signed(call(CPU_ON, [1, start, 1])));
    say!("affinity info of 1: {}", info(1));
    off(1);
    for round in 0..20 {
        for cpu in 1..4 {
            let answer = signed(call(CPU_ON, [cpu, start, cpu]));
            if round == 0 || answer != 0 {
                say!("cpu on, {cpu}: {answer}");
            }
        }
        for cpu in 1..4 {
            if round == 0 {
                wait(cpu);
            } else {
                while SAID[cpu as usize].load(SeqCst) == 0 {
                    spin_loop();
                }
            }
        }
        (1..4).for_each(off);
    }
    say!(
        "affinity info of 0 1 2 3: {} {} {} {}",
        info(0),
        info(1),
        info(2),
        info(3)
    );
}

/// Waits for a vCPU's word and writes it.
fn wait(cpu: u64) {
    let said = loop {
        let said = SAID[cpu as usize].load(SeqCst);
        if said != 0 {
            break said;
        }
        spin_loop();
    };
    say!(
        "vCPU {}: starts with mmu and caches {:x}, state {:x}",
        said >> 32,
        said >> 16 & 0xffff,
        said & 0xffff
    );
}

/// Lets a vCPU switch itself off and waits until it has.
fn off(cpu: u64) {
    SAID[cpu as usize].store(0, SeqCst);
    // One vCPU writes here, and with the MMU off there are no atomic additions.
    let go = &GO[cpu as usize];
    go.store(go.load(SeqCst) + 1, SeqCst);
    while call(AFFINITY_INFO, [cpu, 0, 0]) != 1 {
        spin_loop();
    }
}

pub(crate) fn other(number: usize, started: &Started) -> ! {
    let seen = GO[number].load(SeqCst);
    // M, C and I of SCTLR_EL1.
    let caches = started.sctlr & (1 | 1 << 2 | 1 << 12);
    let state = started.daif | started.level | started.spsel;
    SAID[number].store((number as u64) << 32 | caches << 16 | state, SeqCst);
    while GO[number].load(SeqCst) == seen {
        spin_loop();
    }
    cpu_off()
}
