//! One interrupt's whole state in one word, so that every step of its life is one compare and
//! exchange.

/// Bits 0 to 39 are `GICD_IROUTER` as the guest reads it, 40 to 47 the priority, the rest flags.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct State(pub(crate) u64);

/// The fields of `GICD_IROUTER` that exist: Aff3, the routing mode, Aff2, Aff1, Aff0.
pub(crate) const ROUTE: u64 = 0xff_80ff_ffff;
/// `GICD_IROUTER.Interrupt_Routing_Mode`: any vCPU will do.
const ANY: u64 = 1 << 31;
const PRIORITY_AT: u32 = 40;

pub(crate) const ENABLED: u64 = 1 << 48;
pub(crate) const GROUP1: u64 = 1 << 49;
/// Edge-triggered; without it, level-sensitive.
pub(crate) const EDGE: u64 = 1 << 50;
/// The line is high.
pub(crate) const LINE: u64 = 1 << 51;
/// Pending whatever the line does: an edge, an SGI, or a write to a set-pending register.
pub(crate) const LATCH: u64 = 1 << 52;
pub(crate) const ACTIVE: u64 = 1 << 53;

impl State {
    /// An SPI or a PPI after a reset.
    pub(crate) const RESET: State = State(0);
    pub(crate) const SGI: State = State(EDGE);

    pub(crate) fn has(self, flag: u64) -> bool {
        self.0 & flag != 0
    }

    pub(crate) fn with(self, flag: u64, on: bool) -> State {
        State(if on { self.0 | flag } else { self.0 & !flag })
    }

    pub(crate) fn pending(self) -> bool {
        self.has(LATCH) || self.has(LINE) && !self.has(EDGE)
    }

    /// Some vCPU is to be given this interrupt, as far as the interrupt itself goes.
    pub(crate) fn wanted(self) -> bool {
        self.pending() && self.has(ENABLED) && !self.has(ACTIVE)
    }

    /// After a vCPU has read it from its acknowledge register. A level that is still high keeps it
    /// pending.
    pub(crate) fn acknowledged(self) -> State {
        self.with(ACTIVE, true).with(LATCH, false)
    }

    /// The line is `high` now, and has gone up if `rose`, even if it is low again.
    pub(crate) fn with_line(self, high: bool, rose: bool) -> State {
        let state = self.with(LINE, high);
        if rose && self.has(EDGE) {
            state.with(LATCH, true)
        } else {
            state
        }
    }

    pub(crate) fn line(self) -> bool {
        self.has(LINE)
    }

    pub(crate) fn group(self) -> usize {
        usize::from(self.has(GROUP1))
    }

    pub(crate) fn priority(self) -> u8 {
        (self.0 >> PRIORITY_AT) as u8
    }

    pub(crate) fn with_priority(self, priority: u8) -> State {
        State(self.0 & !(0xff << PRIORITY_AT) | u64::from(priority) << PRIORITY_AT)
    }

    pub(crate) fn route(self) -> u64 {
        self.0 & ROUTE
    }

    pub(crate) fn with_route(self, route: u64) -> State {
        State(self.0 & !ROUTE | route & ROUTE)
    }

    pub(crate) fn any(self) -> bool {
        self.has(ANY)
    }

    /// Aff3.Aff2.Aff1.Aff0 of the vCPU it is for, where not any will do.
    pub(crate) fn affinity(self) -> u32 {
        let route = self.route();
        (route >> 32 << 24 | route & 0xff_ffff) as u32
    }
}
