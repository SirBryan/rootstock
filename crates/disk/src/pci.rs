//! Finds the disk among the PCI devices, gives it addresses, and has it send its interrupt as a message.
use crate::Machine;

/// Registers of every device's configuration.
const COMMAND: u32 = 0x04;
const FIRST_ADDRESS: u32 = 0x10;
const CAPABILITIES: u32 = 0x34;
/// The device may answer at its addresses, and may write to memory.
const ON: u32 = 1 << 1 | 1 << 2;
const NOBODY: u32 = u32::MAX;
const VENDORS_OWN: u32 = 0x09;
const MESSAGES: u32 = 0x11;

/// Where the parts of a virtio device's registers are, as physical addresses.
#[derive(Clone, Copy, Debug, Default)]
pub struct Places {
    pub common: u64,
    pub notify: u64,
    /// So far apart are the doorbells of its queues.
    pub apart: u32,
    pub own: u64,
    /// The entry with its message.
    pub message: u64,
}

/// Finds the first virtio device and makes it ready to use.
pub fn find(machine: &impl Machine) -> Option<Places> {
    (0..32).find_map(|device| {
        if machine.config(device, 0) == NOBODY || !has(machine, device, VENDORS_OWN) {
            return None;
        }
        let at = place(machine, device);
        machine.configure(device, COMMAND, machine.config(device, COMMAND) | ON);
        let mut places = Places::default();
        for (capability, id) in capabilities(machine, device) {
            let word = |n| machine.config(device, capability + n);
            match id {
                VENDORS_OWN => {
                    let (kind, bar) = (word(0) >> 24, word(4) & 0xff);
                    let at = at.get(bar as usize)? + u64::from(word(8));
                    match kind {
                        1 => places.common = at,
                        2 => (places.notify, places.apart) = (at, word(16)),
                        4 => places.own = at,
                        _ => {}
                    }
                }
                MESSAGES => {
                    let table = at.get(word(4) as usize & 7)? + u64::from(word(4) & !7);
                    places.message = table;
                    let (to, what) = machine.message();
                    let entry = machine.reach(table).cast::<u32>();
                    for (n, value) in [to as u32, (to >> 32) as u32, what, 0]
                        .into_iter()
                        .enumerate()
                    {
                        // SAFETY: the first entry of the device's table of messages, which has four words.
                        let word = unsafe { entry.add(n) };
                        // SAFETY: as above.
                        unsafe { word.write_volatile(value) };
                    }
                    machine.configure(device, capability, word(0) | 1 << 31);
                }
                _ => {}
            }
        }
        (places.common != 0 && places.notify != 0).then_some(places)
    })
}

fn has(machine: &impl Machine, device: u32, id: u32) -> bool {
    capabilities(machine, device).any(|(_, its)| its == id)
}

/// The places of a device's capabilities in its configuration, and their kinds.
fn capabilities(machine: &impl Machine, device: u32) -> impl Iterator<Item = (u32, u32)> {
    let listed = machine.config(device, COMMAND) >> 20 & 1 != 0;
    let first = if listed {
        machine.config(device, CAPABILITIES) & 0xfc
    } else {
        0
    };
    let next = move |at: u32| (at != 0).then(|| (at, machine.config(device, at)));
    core::iter::successors(next(first), move |&(_, word)| next(word >> 8 & 0xfc))
        .map(|(at, word)| (at, word & 0xff))
}

/// Gives a device's registers addresses, one behind the other, and says which.
fn place(machine: &impl Machine, device: u32) -> [u64; 6] {
    let (mut places, mut free, mut n) = ([0; 6], machine.window(), 0);
    while n < 6 {
        let register = FIRST_ADDRESS + 4 * n;
        machine.configure(device, register, u32::MAX);
        let size = machine.config(device, register);
        let (is_port, is_long) = (size & 1 != 0, size & 7 == 4);
        if size == 0 || is_port {
            machine.configure(device, register, 0);
            n += 1;
            continue;
        }
        let len = u64::from(!(size & !0xf)) + 1;
        let at = free.next_multiple_of(len);
        machine.configure(device, register, at as u32);
        if is_long {
            machine.configure(device, register + 4, (at >> 32) as u32);
        }
        places[n as usize] = at;
        free = at + len;
        n += if is_long { 2 } else { 1 };
    }
    places
}
