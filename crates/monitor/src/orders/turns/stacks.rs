//! Stacks between which one thread goes to and fro.
use core::arch::naked_asm;
use core::cell::{Cell, RefCell};
use std::boxed::Box;
use std::vec::Vec;

/// What a history takes, many times over. Only the pages that are used have memory.
const WORDS: usize = 1 << 17;
/// At a stack's far end, where nothing may ever write.
const END: u64 = 0x5afe_57ac_5afe_57ac;

/// Where somebody goes on who has paused: his `rsp`, with his registers above it.
#[derive(Default)]
pub(super) struct Paused(Cell<usize>);

/// A stack for one task, by 16 bytes.
pub(super) struct Stack(Box<[u128]>);

thread_local! {
    /// Those that no history uses now.
    static SPARE: RefCell<Vec<Stack>> = const { RefCell::new(Vec::new()) };
}

impl Stack {
    pub(super) fn take() -> Stack {
        let spare = SPARE.with_borrow_mut(Vec::pop);
        spare.unwrap_or_else(|| {
            let mut stack = Stack(vec![0; WORDS].into());
            stack.0[0] = END.into();
            stack
        })
    }

    pub(super) fn give_back(self) {
        assert_eq!(self.0[0], END.into(), "a task needs a larger stack");
        SPARE.with_borrow_mut(|spare| spare.push(self));
    }

    /// Has `body` begin when somebody switches to `paused`. It returns who goes on when it is done.
    pub(super) fn begin<'a, F: FnOnce() -> &'a Paused>(&mut self, body: F, paused: &Paused) {
        let body = Box::into_raw(Box::new(body));
        let its = self.0.as_ptr_range();
        let words = [
            body as usize,
            main::<F> as *const () as usize,
            first as *const () as usize,
            its.start as usize,
            its.start as usize,
            its.end as usize,
        ];
        let start = 2 * WORDS - FRAME;
        for (word, to) in words.into_iter().zip(PLACES) {
            let (at, shift) = ((start + to) / 2, (start + to) % 2 * 64);
            let other = self.0[at] & !(u128::from(u64::MAX) << shift);
            self.0[at] = other | (word as u128) << shift;
        }
        let at = self.0.as_mut_ptr().cast::<usize>().wrapping_add(start) as usize;
        paused.0.set(at);
    }
}

/// The first function of a stack.
extern "C" fn main<'a, F: FnOnce() -> &'a Paused>(body: *mut F) -> ! {
    // SAFETY: of `begin`, and this runs once.
    let to = unsafe { Box::from_raw(body) }();
    // SAFETY: the caller of `begin` keeps to it. Nobody comes back here.
    unsafe { switch(&Paused::default(), to) };
    unreachable!("a task that was done");
}

/// Goes on where `to` has paused, and pauses here.
///
/// # Safety
/// `to` has paused, or is to begin, on a stack that is still there, and nobody has gone on from there since.
pub(super) unsafe fn switch(own: &Paused, to: &Paused) {
    // SAFETY: the caller's word.
    unsafe { exchange(own.0.as_ptr(), to.0.get()) };
}

/// The words of what [`exchange`] leaves on a stack, and which of them hold the body, [`main`], and where it returns to. On Windows also
/// what the thread's block says of its stack: where its memory begins, down to where it may be used, and its end.
#[cfg(all(target_arch = "x86_64", not(windows)))]
const FRAME: usize = 9;
#[cfg(all(target_arch = "x86_64", not(windows)))]
const PLACES: [usize; 3] = [4, 5, 6];
#[cfg(all(target_arch = "x86_64", windows))]
const FRAME: usize = 12;
#[cfg(all(target_arch = "x86_64", windows))]
const PLACES: [usize; 6] = [7, 8, 9, 0, 1, 2];
#[cfg(target_arch = "aarch64")]
const FRAME: usize = 20;
#[cfg(target_arch = "aarch64")]
const PLACES: [usize; 3] = [0, 1, 11];

/// Stores what a function has to keep, and `rsp` in `own`, and takes all that from `to`.
#[cfg(all(target_arch = "x86_64", not(windows)))]
#[unsafe(naked)]
unsafe extern "sysv64" fn exchange(own: *mut usize, to: usize) {
    naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov [rdi], rsp",
        "mov rsp, rsi",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    )
}

/// As above. Windows looks up in the thread's block where the stack is, for a function with much on it and for a panic. What else its own
/// functions have to keep, those that call this one keep themselves, as it is none of them.
#[cfg(all(target_arch = "x86_64", windows))]
#[unsafe(naked)]
unsafe extern "sysv64" fn exchange(own: *mut usize, to: usize) {
    naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "push qword ptr gs:[0x8]",
        "push qword ptr gs:[0x10]",
        "push qword ptr gs:[0x1478]",
        "mov [rdi], rsp",
        "mov rsp, rsi",
        "pop qword ptr gs:[0x1478]",
        "pop qword ptr gs:[0x10]",
        "pop qword ptr gs:[0x8]",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    )
}

/// `rbx` is the body, `rbp` is [`main`], which may write 32 bytes above where it returns to.
#[cfg(all(target_arch = "x86_64", windows))]
#[unsafe(naked)]
unsafe extern "sysv64" fn first() {
    naked_asm!(
        "mov rcx, rbx",
        "mov rax, rbp",
        "xor ebp, ebp",
        "sub rsp, 32",
        "call rax",
        "ud2"
    )
}

/// `rbx` is the body, `rbp` is [`main`].
#[cfg(all(target_arch = "x86_64", not(windows)))]
#[unsafe(naked)]
unsafe extern "sysv64" fn first() {
    naked_asm!(
        "mov rdi, rbx",
        "mov rax, rbp",
        "xor ebp, ebp",
        "call rax",
        "ud2"
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn exchange(own: *mut usize, to: usize) {
    naked_asm!(
        "sub sp, sp, #160",
        "stp x19, x20, [sp]",
        "stp x21, x22, [sp, #16]",
        "stp x23, x24, [sp, #32]",
        "stp x25, x26, [sp, #48]",
        "stp x27, x28, [sp, #64]",
        "stp x29, x30, [sp, #80]",
        "stp d8, d9, [sp, #96]",
        "stp d10, d11, [sp, #112]",
        "stp d12, d13, [sp, #128]",
        "stp d14, d15, [sp, #144]",
        "mov x9, sp",
        "str x9, [x0]",
        "mov sp, x1",
        "ldp x19, x20, [sp]",
        "ldp x21, x22, [sp, #16]",
        "ldp x23, x24, [sp, #32]",
        "ldp x25, x26, [sp, #48]",
        "ldp x27, x28, [sp, #64]",
        "ldp x29, x30, [sp, #80]",
        "ldp d8, d9, [sp, #96]",
        "ldp d10, d11, [sp, #112]",
        "ldp d12, d13, [sp, #128]",
        "ldp d14, d15, [sp, #144]",
        "add sp, sp, #160",
        "ret",
    )
}

/// `x19` is the body, `x20` is [`main`].
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn first() {
    naked_asm!("mov x0, x19", "blr x20", "brk #1")
}
