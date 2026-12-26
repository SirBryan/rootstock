//! What a vCPU's CPU interface lets through: the priority mask, the binary points, and the
//! priorities of the interrupts being handled.

use crate::state::State;

/// Priorities have 5 bits, the high ones of their byte, so 32 levels, and one active priorities
/// register for each group holds them all.
pub(crate) const PRIORITY_BITS: u32 = 5;
pub(crate) const PRIORITY_MASK: u8 = 0xff << (8 - PRIORITY_BITS);
/// `ICC_RPR_EL1` with nothing being handled.
const IDLE: u8 = 0xff;
/// The lowest binary points there can be: all 5 bits decide preemption.
const LOWEST_POINT: [u32; 2] = [2, 3];

/// The fields of `ICC_PMR_EL1`, `ICC_BPR0_EL1`, `ICC_BPR1_EL1` and `ICC_CTLR_EL1` that change, in
/// one word: another vCPU that offers an interrupt here reads them all at once.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Control(pub(crate) u32);

const POINT_AT: [u32; 2] = [8, 11];
/// `ICC_CTLR_EL1.CBPR` and `EOImode`, two bits at this place.
const MODE_AT: u32 = 14;
const COMMON_POINT: u32 = 1;
const SPLIT_END: u32 = 2;

impl Control {
    pub(crate) const RESET: Control =
        Control(LOWEST_POINT[0] << POINT_AT[0] | LOWEST_POINT[1] << POINT_AT[1]);

    pub(crate) fn mask(self) -> u8 {
        self.0 as u8
    }

    pub(crate) fn with_mask(self, mask: u8) -> Control {
        Control(self.0 & !0xff | u32::from(mask & PRIORITY_MASK))
    }

    /// `ICC_CTLR_EL1`'s two bits that can be written.
    pub(crate) fn mode(self) -> u32 {
        self.0 >> MODE_AT & (COMMON_POINT | SPLIT_END)
    }

    pub(crate) fn with_mode(self, mode: u32) -> Control {
        let bits = COMMON_POINT | SPLIT_END;
        Control(self.0 & !(bits << MODE_AT) | (mode & bits) << MODE_AT)
    }

    /// Ending an interrupt leaves it active, until `ICC_DIR_EL1` is written.
    pub(crate) fn split_end(self) -> bool {
        self.mode() & SPLIT_END != 0
    }

    pub(crate) fn common_point(self) -> bool {
        self.mode() & COMMON_POINT != 0
    }

    /// `ICC_BPR0_EL1` or `ICC_BPR1_EL1`.
    pub(crate) fn point(self, group: usize) -> u32 {
        if group == 1 && self.common_point() {
            return (self.point(0) + 1).min(7);
        }
        self.0 >> POINT_AT[group] & 7
    }

    pub(crate) fn with_point(self, group: usize, point: u32) -> Control {
        if group == 1 && self.common_point() {
            return self;
        }
        let point = (point & 7).max(LOWEST_POINT[group]);
        Control(self.0 & !(7 << POINT_AT[group]) | point << POINT_AT[group])
    }

    /// The part of a priority that decides preemption (`GroupBits` in the specification). Group 1's
    /// register counts from one more than group 0's.
    fn deciding(self, group: usize, priority: u8) -> u8 {
        let point = if self.common_point() {
            self.point(0)
        } else {
            self.point(group) - group as u32
        };
        priority & (0xfe_u32 << point) as u8
    }

    /// The interrupt is signalled, being the first of those that wait (`CanSignalInterrupt`).
    pub(crate) fn admits(self, state: State, active: Active) -> bool {
        let running = active.priority();
        let level = |priority| self.deciding(state.group(), priority);
        state.priority() < self.mask()
            && (running == IDLE || level(state.priority()) < level(running))
    }
}

/// `ICC_AP0R0_EL1` in the low half and `ICC_AP1R0_EL1` in the high one: a bit for each of the 32
/// levels, the most urgent one lowest.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Active(pub(crate) u64);

impl Active {
    pub(crate) fn of(self, group: usize) -> u32 {
        (self.0 >> (32 * group)) as u32
    }

    pub(crate) fn with(self, group: usize, bits: u32) -> Active {
        let at = 32 * group;
        Active(self.0 & !(0xffff_ffff << at) | u64::from(bits) << at)
    }

    /// An interrupt has been acknowledged.
    pub(crate) fn raised(self, state: State, control: Control) -> Active {
        let group = state.group();
        let level = control.deciding(group, state.priority()) >> (8 - PRIORITY_BITS);
        self.with(group, self.of(group) | 1 << level)
    }

    /// The group with the most urgent active priority.
    pub(crate) fn group(self) -> Option<usize> {
        let [zero, one] = [0, 1].map(|group| self.of(group).trailing_zeros());
        (self.0 != 0).then_some(usize::from(one < zero))
    }

    /// Without the most urgent priority of `group`.
    pub(crate) fn dropped(self, group: usize) -> Active {
        let bits = self.of(group);
        self.with(group, bits & bits.wrapping_sub(1))
    }

    /// The running priority, as `ICC_RPR_EL1` has it.
    pub(crate) fn priority(self) -> u8 {
        let level = (self.of(0) | self.of(1)).trailing_zeros();
        if level == 32 {
            IDLE
        } else {
            (level << (8 - PRIORITY_BITS)) as u8
        }
    }
}
