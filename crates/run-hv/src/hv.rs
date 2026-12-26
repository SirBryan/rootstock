//! Apple's Hypervisor framework, as much of it as this program uses: the numbers and layouts of its
//! public headers.
use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};

#[link(name = "Hypervisor", kind = "framework")]
unsafe extern "C" {
    fn hv_vm_create(config: *mut c_void) -> u32;
    fn hv_vm_destroy() -> u32;
    fn hv_vm_map(from: *mut c_void, at: u64, len: usize, access: u64) -> u32;
    fn hv_gic_config_create() -> *mut c_void;
    fn hv_gic_config_set_distributor_base(config: *mut c_void, at: u64) -> u32;
    fn hv_gic_config_set_redistributor_base(config: *mut c_void, at: u64) -> u32;
    fn hv_gic_create(config: *mut c_void) -> u32;
    fn hv_vcpu_create(vcpu: *mut u64, exit: *mut *const Exit, config: *mut c_void) -> u32;
    fn hv_vcpu_destroy(vcpu: u64) -> u32;
    fn hv_vcpu_set_trap_debug_exceptions(vcpu: u64, trap: bool) -> u32;
    fn hv_vcpu_set_trap_debug_reg_accesses(vcpu: u64, trap: bool) -> u32;
    fn hv_vcpu_run(vcpu: u64) -> u32;
    fn hv_vcpus_exit(vcpus: *const u64, count: u32) -> u32;
    fn hv_vcpu_get_reg(vcpu: u64, register: u32, value: *mut u64) -> u32;
    fn hv_vcpu_set_reg(vcpu: u64, register: u32, value: u64) -> u32;
    fn hv_vcpu_set_sys_reg(vcpu: u64, register: u16, value: u64) -> u32;
    fn hv_vcpu_get_sys_reg(vcpu: u64, register: u16, value: *mut u64) -> u32;
}

#[link(name = "System")]
unsafe extern "C" {
    fn os_release(object: *mut c_void);
}

/// Registers by the framework's numbers; X0 to X30 are 0 to 30.
pub(crate) const PC: u32 = 31;
pub(crate) const CPSR: u32 = 34;
/// System registers by their encoding.
pub(crate) const MPIDR_EL1: u16 = 0xc005;
pub(crate) const SCTLR_EL1: u16 = 0xc080;
pub(crate) const SPSR_EL1: u16 = 0xc200;
pub(crate) const ELR_EL1: u16 = 0xc201;
pub(crate) const ESR_EL1: u16 = 0xc290;
pub(crate) const VBAR_EL1: u16 = 0xc600;
const READ_WRITE_RUN: u64 = 7;

pub(crate) const CANCELED: u32 = 0;
pub(crate) const EXCEPTION: u32 = 1;

/// Why a vCPU came back.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Exit {
    pub(crate) reason: u32,
    pub(crate) syndrome: u64,
    pub(crate) virtual_address: u64,
    pub(crate) physical_address: u64,
}

pub(crate) type Error = Box<dyn std::error::Error + Send + Sync>;

fn check(what: &str, answer: u32) -> Result<(), Error> {
    if answer == 0 {
        Ok(())
    } else {
        Err(format!("{what}: error {answer:#x}").into())
    }
}

/// The virtual machine; a process has at most one.
pub(crate) struct Vm {
    memory: NonNull<c_void>,
    len: usize,
}
// SAFETY: the memory is only written before the machine starts.
unsafe impl Sync for Vm {}

impl Vm {
    /// A machine with `load` at the start of `len` bytes of memory at `at`, offset by `offset`.
    pub(crate) fn new(at: u64, len: usize, offset: usize, load: &[u8]) -> Result<Vm, Error> {
        if offset + load.len() > len {
            return Err("the programs' file doesn't fit".into());
        }
        // SAFETY: a new machine; the framework refuses a second one.
        let answer = unsafe { hv_vm_create(null_mut()) };
        check("making a virtual machine (is this signed for it?)", answer)?;
        let access = libc::PROT_READ | libc::PROT_WRITE;
        let kind = libc::MAP_PRIVATE | libc::MAP_ANON;
        // SAFETY: a new mapping at an address of the system's choice.
        let memory = unsafe { libc::mmap(null_mut(), len, access, kind, -1, 0) };
        let memory = NonNull::new(memory).filter(|m| m.as_ptr() != libc::MAP_FAILED);
        let vm = Vm {
            memory: memory.ok_or("no memory for the machine")?,
            len,
        };
        // SAFETY: inside the mapping, checked above.
        let to = unsafe { vm.memory.cast::<u8>().add(offset) };
        // SAFETY: as above, and `load` is not part of a new mapping.
        unsafe { to.copy_from_nonoverlapping(NonNull::from(load).cast(), load.len()) };
        // SAFETY: the mapping lives as long as the machine.
        check("giving the machine memory", unsafe {
            hv_vm_map(vm.memory.as_ptr(), at, len, READ_WRITE_RUN)
        })?;
        Ok(vm)
    }

    /// Adds the interrupt controller, before the first vCPU.
    pub(crate) fn interrupts(&self, distributor: u64, redistributors: u64) -> Result<(), Error> {
        // SAFETY: a new object, ours to release.
        let config = unsafe { hv_gic_config_create() };
        // SAFETY: the object is a configuration.
        let answer = unsafe { hv_gic_config_set_distributor_base(config, distributor) };
        check("placing the distributor", answer)?;
        // SAFETY: as above.
        let answer = unsafe { hv_gic_config_set_redistributor_base(config, redistributors) };
        check("placing the redistributors", answer)?;
        // SAFETY: as above; there is a machine and no vCPU yet.
        check("making the interrupt controller", unsafe {
            hv_gic_create(config)
        })?;
        // SAFETY: ours, and not used again.
        unsafe { os_release(config) };
        Ok(())
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        // SAFETY: every vCPU is gone by now, as each borrows the machine.
        unsafe { hv_vm_destroy() };
        // SAFETY: the mapping is ours, and the machine that used it is gone.
        unsafe { libc::munmap(self.memory.as_ptr(), self.len) };
    }
}

/// A vCPU. It stays on the thread that made it.
pub(crate) struct Vcpu<'a> {
    pub(crate) id: u64,
    exit: *const Exit,
    vm: std::marker::PhantomData<&'a Vm>,
}

impl Vcpu<'_> {
    pub(crate) fn new(_: &Vm) -> Result<Vcpu<'_>, Error> {
        let (mut id, mut exit) = (0, std::ptr::null());
        // SAFETY: both places are good for the call.
        check("making a vCPU", unsafe {
            hv_vcpu_create(&raw mut id, &raw mut exit, null_mut())
        })?;
        // Breakpoints and what else belongs to debugging is the program's own.
        // SAFETY: this thread's vCPU.
        let answer = unsafe { hv_vcpu_set_trap_debug_exceptions(id, false) };
        check("leaving debug exceptions to the machine", answer)?;
        // SAFETY: as above.
        let answer = unsafe { hv_vcpu_set_trap_debug_reg_accesses(id, false) };
        check("leaving debug registers to the machine", answer)?;
        Ok(Vcpu {
            id,
            exit,
            vm: std::marker::PhantomData,
        })
    }

    /// Runs until something is to be done here.
    pub(crate) fn run(&self) -> Result<Exit, Error> {
        // SAFETY: this thread made the vCPU.
        check("running a vCPU", unsafe { hv_vcpu_run(self.id) })?;
        // SAFETY: the framework's place for it, which only a run changes.
        Ok(unsafe { self.exit.read() })
    }

    pub(crate) fn get(&self, register: u32) -> Result<u64, Error> {
        let mut value = 0;
        // SAFETY: this thread's vCPU, and a place that is good for the call.
        check("reading a register", unsafe {
            hv_vcpu_get_reg(self.id, register, &raw mut value)
        })?;
        Ok(value)
    }

    pub(crate) fn set(&self, register: u32, value: u64) -> Result<(), Error> {
        // SAFETY: this thread's vCPU.
        check("writing a register", unsafe {
            hv_vcpu_set_reg(self.id, register, value)
        })
    }

    pub(crate) fn get_system(&self, register: u16) -> Result<u64, Error> {
        let mut value = 0;
        // SAFETY: this thread's vCPU, and a place that is good for the call.
        let answer = unsafe { hv_vcpu_get_sys_reg(self.id, register, &raw mut value) };
        check("reading a system register", answer)?;
        Ok(value)
    }

    pub(crate) fn set_system(&self, register: u16, value: u64) -> Result<(), Error> {
        // SAFETY: this thread's vCPU.
        let answer = unsafe { hv_vcpu_set_sys_reg(self.id, register, value) };
        check(&format!("writing system register {register:#x}"), answer)
    }
}

impl Drop for Vcpu<'_> {
    fn drop(&mut self) {
        // SAFETY: this thread's vCPU, not used again.
        unsafe { hv_vcpu_destroy(self.id) };
    }
}

/// Has the vCPUs come back from their run, or from their next one.
pub(crate) fn call_back(vcpus: &[u64]) {
    // SAFETY: the framework ignores vCPUs that are gone.
    unsafe { hv_vcpus_exit(vcpus.as_ptr(), vcpus.len() as u32) };
}
