//! What a host gives the runtime: the monitor, or a test host such as `run-user`
//! (docs/interfaces.md, section 6).

use state::{Cpu, Vcpu};
use unit::{Ctx, SpaceId, Stub, Unit};

/// The CPU's registers as translated code left them, or as it is to find them. A host's assembly
/// fills and loads it; what the registers mean is the runtime's to say.
#[derive(Clone, Debug)]
#[repr(C, align(64))]
pub struct Frame {
    /// `xmm0` to `xmm15`, and on to 31 where the plan uses them.
    pub v: [[u64; 2]; 32],
    /// By their numbers in the encoding: `rax`, `rcx`, `rdx`, `rbx`, `rsp`, `rbp`, `rsi`, `rdi`, `r8`
    /// to `r15`.
    pub gpr: [u64; 16],
    pub rip: u64,
    pub eflags: u64,
    pub mxcsr: u64,
}

impl Frame {
    /// EFLAGS' trap flag: an interruption after one instruction.
    pub const TRAP: u64 = 1 << 8;

    /// Everything zero but what the CPU wants set.
    pub const RESET: Frame = Frame {
        v: [[0; 2]; 32],
        gpr: [0; 16],
        rip: 0,
        eflags: 1 << 1,
        // All exceptions masked, rounding to the nearest.
        mxcsr: 0x1f80,
    };
}

/// Why translated code stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// It called a stub: [`Frame::rip`] is the address after the call, which is off the stack
    /// again. It jumps to [`Stub::Lookup`] and [`Stub::Link`]; then `rip` means nothing.
    Stub(Stub),
    /// The instruction at [`Frame::rip`] may not access memory at `va`, and did nothing.
    Fault { va: u64, write: bool },
    /// An interrupt, a request of another vCPU, or [`Frame::TRAP`]: the instruction at
    /// [`Frame::rip`] is the next one.
    Interrupted,
}

/// How a vCPU goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// After the instruction. After a fault: the same instruction again.
    Resume,
    /// At this ARM address, in the context the host left in [`Vcpu`].
    Goto(u64),
    /// Not at all: [`crate::Runtime::run`] returns.
    Leave,
}

/// Why an ARM instruction does not end like others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exception {
    /// With its immediate.
    Svc(u16),
    Hvc(u16),
    Brk(u16),
    /// The word.
    Undefined(u32),
    Eret,
    /// The next instruction cannot be fetched: [`Cpu::pc`] is not mapped, or not executable.
    Fetch(Fault),
    /// [`Cpu::pc`] is not a multiple of 4.
    Misaligned,
}

/// A page-table walk that ended without a page, or without the right. The host knows what it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault(pub u32);

/// A system register: bits 20 to 5 of the words that name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct SysReg(pub u16);

/// A page of ARM code, copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodePage {
    /// How many words it has: 4096, or 1024 for a page of 4 KiB.
    pub words: usize,
    /// Its ARM physical address.
    pub frame: u64,
    /// [`SpaceId::GLOBAL`] if the mapping is.
    pub space: SpaceId,
}

/// The most words a page has.
pub const PAGE_WORDS: usize = 4096;

/// The machine around translated code. Where `vcpu` is passed, all ARM registers are in it, and `pc`
/// is the address of the instruction in question.
pub trait Host {
    /// Loads the CPU from `frame` and goes to `frame.rip`. Returns once translated code has left, with
    /// the CPU's registers in `frame`. `rbp` is already the vCPU's address plus [`state::BIAS`].
    fn enter(&mut self, vcpu: &mut Vcpu, frame: &mut Frame) -> Left;

    /// What `rsp` is when the return stack of EL0, or of EL1, is empty: it points at a pair whose ARM
    /// address no instruction has.
    fn empty_returns(&self, el1: bool) -> u64;

    /// The address space the vCPU is in.
    fn space(&self, vcpu: &Vcpu) -> SpaceId;

    /// Walks to the page `va` is on, with execute permission for the current context, then copies its
    /// words with volatile reads.
    fn code_page(
        &mut self,
        vcpu: &Vcpu,
        va: u64,
        to: &mut [u32; PAGE_WORDS],
    ) -> Result<CodePage, Fault>;

    /// [`Next::Resume`] goes on after the instruction; after [`Exception::Fetch`] it tries again.
    fn exception(&mut self, vcpu: &mut Vcpu, exception: Exception) -> Next;

    /// A load or store that the CPU refused. [`Next::Resume`] once it would work.
    fn data_fault(&mut self, vcpu: &mut Vcpu, va: u64, write: bool) -> Next;

    /// `None`: undefined here.
    fn sys_read(&mut self, vcpu: &mut Vcpu, register: SysReg) -> Option<u64>;

    /// `None`: undefined here.
    fn sys_write(&mut self, vcpu: &mut Vcpu, register: SysReg, value: u64) -> Option<Next>;

    /// `TLBI`, `IC`, `DC` or `AT`, by its word, with the value of its register.
    ///
    /// Here and in every call below but `read` and `write`, the vCPU is out of translated code and uses
    /// nothing of the cache, so the host may call [`cache::Cache::quiet`] for it and wait for others.
    fn maintain(&mut self, vcpu: &mut Vcpu, word: u32, value: u64) -> Next;

    /// `DSB` or `ISB`, by its word: what was queued is finished on return.
    fn synchronize(&mut self, vcpu: &mut Vcpu, word: u32) -> Next;

    /// `WFI`, `WFE`, `SEV` or `YIELD`, by its word.
    fn wait(&mut self, vcpu: &mut Vcpu, word: u32) -> Next;

    /// An interrupt or a request arrived. [`Next::Resume`]: go on where it was.
    fn interrupted(&mut self, vcpu: &mut Vcpu) -> Next;

    /// Reads guest memory as the vCPU would.
    fn read(&mut self, vcpu: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64>;

    /// Writes it. The error is the first address that failed.
    fn write(&mut self, vcpu: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64>;
}

/// The translator, or a stand-in for it.
pub trait Translate {
    /// Makes the unit entered at `words[entry]`; `va` is the address of `words[0]`. `out` is empty.
    /// False: there is no room.
    fn translate(&mut self, words: &[u32], va: u64, entry: u32, ctx: Ctx, out: &mut Unit) -> bool;

    /// [`Stub::Op`]: does the instruction `word` on the registers.
    fn operate(&mut self, number: u16, cpu: &mut Cpu, word: u32);

    /// [`Stub::Mem`]: does the instruction `word`, with its accesses through [`Host::read`] and
    /// [`Host::write`]. An error changes no register, and names the address and whether it was a
    /// write.
    fn access(
        &mut self,
        number: u16,
        vcpu: &mut Vcpu,
        word: u32,
        host: &mut dyn Host,
    ) -> Result<(), (u64, bool)>;
}
