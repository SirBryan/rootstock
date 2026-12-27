//! Several vCPUs in one process, which run the same translated code on the same memory.

use std::sync::atomic::{Ordering::SeqCst, fence};

use by_hand::Translator;
use cache::Cache;
use run_user::{Code, Thread};
use runtime::{
    AfterFault, CodePage, Exception, Fault, Frame, Host, Left, Memory, Next, PAGE_WORDS, Runtime,
    Stopped, SysReg, Translate, Undone,
};
use state::{Cpu, Features, Plan, Vcpu};
use unit::SpaceId;

pub(crate) const VCPUS: usize = 4;
pub(crate) const CODE_AT: u64 = 0x100_0000_0000;
const SPACE: SpaceId = SpaceId(0);

/// A vCPU that begins at one of the words.
pub(crate) fn starting_at(word: usize) -> Box<Vcpu> {
    let mut vcpu = Box::new(Vcpu::RESET);
    vcpu.cpu.pc = CODE_AT + 4 * word as u64;
    vcpu
}
/// What the vCPUs have in common: they run the same units.
pub(crate) struct Machine {
    words: Vec<u32>,
    code: Code,
    cache: Cache,
    pub(crate) plan: Plan,
}

/// One vCPU's host.
struct Vm<'a> {
    machine: &'a Machine,
    thread: Thread,
    /// Host instructions until an interrupt. Without it there is none, and nothing is stepped.
    interrupt_in: Option<u64>,
    interrupted: bool,
    /// What is to be true where the interrupt is taken.
    check: &'a dyn Fn(&Cpu),
}

#[expect(clippy::unwrap_used, reason = "a helper of the tests here")]
impl Machine {
    pub(crate) fn new(words: impl Into<Vec<u32>>) -> Machine {
        let (code, [user, kernel]) = Code::new(1 << 16, 1 << 16).unwrap();
        Machine {
            words: words.into(),
            code,
            cache: Cache::new(user, kernel, VCPUS, 1 << 10),
            plan: Plan::new(Features::default()),
        }
    }

    /// Runs until it goes past the last. Whether an interrupt came is the answer.
    pub(crate) fn run(
        &self,
        number: usize,
        vcpu: &mut Vcpu,
        interrupt_in: Option<u64>,
        check: &dyn Fn(&Cpu),
    ) -> bool {
        let mut translator = Translator::new(self.plan.clone());
        self.run_by(&mut translator, number, vcpu, interrupt_in, check)
    }

    /// The same with this translator.
    pub(crate) fn run_by(
        &self,
        translator: &mut impl Translate,
        number: usize,
        vcpu: &mut Vcpu,
        interrupt_in: Option<u64>,
        check: &dyn Fn(&Cpu),
    ) -> bool {
        let mut vm = Vm {
            machine: self,
            thread: Thread::new(self.code, &self.plan).unwrap(),
            interrupt_in,
            interrupted: false,
            check,
        };
        let stopped = Runtime::new(&self.cache, &self.code, &self.plan, number)
            .run(vcpu, &mut vm, translator);
        assert_eq!(stopped, Stopped::Left);
        assert_eq!(vcpu.cpu.pc, self.end(), "it stopped at a word");
        vm.interrupted
    }

    pub(crate) fn end(&self) -> u64 {
        CODE_AT + 4 * self.words.len() as u64
    }
}

impl Host for Vm<'_> {
    unsafe fn enter(&mut self, vcpu: &mut Vcpu, frame: &mut Frame) -> Left {
        // SAFETY: the caller's word, here and below. The programs reach nothing but a `Shared`.
        let mut enter = |frame: &mut Frame| unsafe { self.thread.enter(vcpu, frame) };
        let asked = frame.eflags & Frame::TRAP != 0;
        while let Some(left) = self.interrupt_in {
            if left == 0 && !asked {
                self.interrupt_in = None;
                return Left::Interrupted;
            }
            self.interrupt_in = Some(left.saturating_sub(1));
            frame.eflags |= Frame::TRAP;
            let left = enter(frame);
            if left != Left::Interrupted || asked {
                return left;
            }
        }
        enter(frame)
    }

    fn empty_returns(&self, _: bool) -> u64 {
        self.thread.empty_returns()
    }

    fn space(&mut self, _: &Vcpu) -> SpaceId {
        SPACE
    }

    fn code_page(&mut self, _: &Vcpu, va: u64) -> Result<CodePage, Fault> {
        if va == self.machine.end() {
            return Err(Fault(0));
        }
        Ok(CodePage {
            words: PAGE_WORDS,
            frame: 0,
        })
    }

    fn copy_code(
        &mut self,
        _: &Vcpu,
        _: &CodePage,
        to: &mut [u32; PAGE_WORDS],
    ) -> Result<(), Fault> {
        to.fill(0);
        to[..self.machine.words.len()].copy_from_slice(&self.machine.words);
        Ok(())
    }

    fn exception(&mut self, _: &mut Vcpu, _: Exception) -> Next {
        Next::Leave
    }

    fn data_fault(&mut self, _: &mut Vcpu, _: u32, _: u64, _: bool) -> AfterFault {
        Next::Leave.into()
    }

    fn sys_read(&mut self, _: &mut Vcpu, _: SysReg) -> Option<u64> {
        None
    }

    fn sys_write(&mut self, _: &mut Vcpu, _: SysReg, _: u64) -> Option<Next> {
        None
    }

    fn maintain(&mut self, _: &mut Vcpu, _: u32, _: u64) -> Next {
        Next::Leave
    }

    fn synchronize(&mut self, _: &mut Vcpu, _: u32) -> Next {
        fence(SeqCst);
        Next::Resume
    }

    fn wait(&mut self, _: &mut Vcpu, _: u32) -> Next {
        Next::Leave
    }

    fn call_others(&mut self) {}

    fn interrupted(&mut self, vcpu: &mut Vcpu) -> Next {
        self.interrupted = true;
        (self.check)(&vcpu.cpu);
        Next::Resume
    }
}

impl Memory for Vm<'_> {
    fn read(&mut self, _: &Vcpu, va: u64, _: &mut [u8]) -> Result<(), u64> {
        Err(va)
    }

    fn write(&mut self, _: &Vcpu, va: u64, _: &[u8]) -> Result<(), u64> {
        Err(va)
    }

    fn exchange(&mut self, _: &Vcpu, _: u64, _: usize, _: u128, _: u128) -> Result<u128, Undone> {
        Err(Undone::Unknown)
    }
}
