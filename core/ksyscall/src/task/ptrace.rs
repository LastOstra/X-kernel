// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Ptrace tracing control and tracee inspection.
//!
//! A tracer drives a traced child through its stops: it waits for the child to
//! park, inspects the child's registers, memory, or stop payload, then releases
//! it again. This phase covers the request set a syscall tracer needs —
//! establishing tracing, syscall-entry/exit stops, register and memory access,
//! continue, detach, and the stop payload — over a child that asked to be traced
//! by its own parent.

use alloc::sync::Arc;

use kerrno::{KError, KResult};
use kprocess::AsThread;
use ktask::KtaskRef;
use posix_types::UserPtr;

/// The child asks its parent to trace it.
const PTRACE_TRACEME: u32 = 0;
/// Read a word of the tracee's text space.
const PTRACE_PEEKTEXT: u32 = 1;
/// Read a word of the tracee's data space.
const PTRACE_PEEKDATA: u32 = 2;
/// Write a word of the tracee's text space.
const PTRACE_POKETEXT: u32 = 4;
/// Write a word of the tracee's data space.
const PTRACE_POKEDATA: u32 = 5;
/// Attach to a running process and trace it as its own child.
const PTRACE_ATTACH: u32 = 16;
/// Release a stopped tracee without further syscall stops.
const PTRACE_CONT: u32 = 7;
/// Read the tracee's general-purpose register frame.
const PTRACE_GETREGS: u32 = 12;
/// Write the tracee's general-purpose register frame.
const PTRACE_SETREGS: u32 = 13;
/// Release a stopped tracee and stop tracing it.
const PTRACE_DETACH: u32 = 17;
/// Release a stopped tracee and stop at the next syscall entry/exit.
const PTRACE_SYSCALL: u32 = 24;
/// Set tracing options.
const PTRACE_SETOPTIONS: u32 = 0x4200;
/// Read the payload of the stop the tracee is parked in.
const PTRACE_GETSIGINFO: u32 = 0x4202;
/// Start tracing without sending a stop signal.
const PTRACE_SEIZE: u32 = 0x4206;
/// Force a seized tracee to report a stop.
const PTRACE_INTERRUPT: u32 = 0x4207;

/// Option: syscall stops report `SIGTRAP | 0x80` so a tracer can tell them apart
/// from a genuine `SIGTRAP`.
const PTRACE_O_TRACESYSGOOD: u32 = 1;

/// Dispatches a ptrace request.
///
/// `addr` and `data` are request-specific: a tracee address, a word value, a
/// signal number, or a user pointer to a register frame or stop payload.
///
/// # Errors
///
/// Returns [`KError::InvalidInput`] for an unknown request, an out-of-range
/// delivery signal, or an unsupported option; [`KError::NoSuchProcess`] when the
/// target is not a traced child of the caller or is not in the required stop;
/// and the access, memory, or user-copy error of the underlying operation.
pub(crate) fn sys_ptrace(request: u32, pid: u32, addr: usize, data: usize) -> KResult<isize> {
    match request {
        PTRACE_TRACEME => traceme(),
        PTRACE_ATTACH => attach_child(pid, false),
        PTRACE_SEIZE => attach_child(pid, true),
        PTRACE_INTERRUPT => interrupt_child(pid),
        PTRACE_SETOPTIONS => set_options(pid, data),
        PTRACE_GETSIGINFO => get_siginfo(pid, data),
        PTRACE_GETREGS => get_regs(pid, data),
        PTRACE_SETREGS => set_regs(pid, data),
        PTRACE_PEEKTEXT | PTRACE_PEEKDATA => peek(pid, addr),
        PTRACE_POKETEXT | PTRACE_POKEDATA => poke(pid, addr, data),
        PTRACE_CONT => release(pid, false, data),
        PTRACE_SYSCALL => release(pid, true, data),
        PTRACE_DETACH => detach(pid, data),
        _ => Err(KError::InvalidInput),
    }
}

/// Marks the calling thread traced by its parent.
fn traceme() -> KResult<isize> {
    let thread = kprocess::current_user_thread();
    if thread.ptrace().is_ptraced() {
        return Err(KError::OperationNotPermitted);
    }
    kprocess::ptrace::install_signal_hook();
    // A tracee reports stops and exits to its parent, which is also its tracer
    // here, so link the process-level wait-parent relationship too.
    if let Some(parent) = thread.process().parent() {
        kprocess::ptrace::link(&parent, thread.process());
    }
    thread.ptrace().set_ptraced(true);
    Ok(0)
}

/// Starts tracing a running process.
///
/// `seize` distinguishes the two entry styles: a plain attach also requests an
/// initial stop so the tracer sees the tracee parked, while a seize only takes
/// over the relationship and leaves the tracee running until interrupted.
fn attach_child(pid: u32, seize: bool) -> KResult<isize> {
    let task = kprocess::scheduler::task_by_tid(pid)?;
    let thread = task.as_thread();
    let caller = kprocess::current_user_thread();
    // A process cannot trace its own thread group, an exited one, or one
    // already traced by someone else.
    if Arc::ptr_eq(thread.process(), caller.process()) || thread.process().is_exited() {
        return Err(KError::OperationNotPermitted);
    }
    if thread.ptrace().is_ptraced() {
        return Err(KError::OperationNotPermitted);
    }
    kprocess::ptrace::check_attach_real_creds_access(&caller, thread)?;
    kprocess::ptrace::attach(caller.process(), thread.process(), seize);
    Ok(0)
}

/// Forces a seized tracee to report a stop to its tracer.
fn interrupt_child(pid: u32) -> KResult<isize> {
    let task = kprocess::scheduler::task_by_tid(pid)?;
    let thread = task.as_thread();
    let caller = kprocess::current_user_thread();
    let wait_parent = thread
        .process()
        .wait_parent()
        .ok_or(KError::NoSuchProcess)?;
    if !Arc::ptr_eq(&wait_parent, caller.process()) || !thread.ptrace().is_ptraced() {
        return Err(KError::NoSuchProcess);
    }
    kprocess::ptrace::interrupt(thread.process());
    Ok(0)
}

/// Resolves a traced child of the caller, checking tracing parenthood and access.
///
/// `require_stop` additionally demands the child be parked in a ptrace-stop,
/// which every inspection and release request needs so the tracee's state is
/// stable while the tracer acts on it.
fn traced_child(pid: u32, require_stop: bool) -> KResult<KtaskRef> {
    let task = kprocess::scheduler::task_by_tid(pid)?;
    let thread = task.as_thread();
    if !thread.ptrace().is_ptraced() {
        return Err(KError::NoSuchProcess);
    }
    if require_stop && !thread.ptrace().in_stop() {
        return Err(KError::NoSuchProcess);
    }
    let caller = kprocess::current_user_thread();
    let wait_parent = thread
        .process()
        .wait_parent()
        .ok_or(KError::NoSuchProcess)?;
    if !Arc::ptr_eq(&wait_parent, caller.process()) {
        return Err(KError::NoSuchProcess);
    }
    kprocess::ptrace::check_attach_real_creds_access(&caller, thread)?;
    Ok(task)
}

/// Validates a signal the tracer chose to deliver on release.
fn valid_signal(signal: i32) -> KResult<()> {
    if signal < 0 || signal as usize > ksignal::MAX_SIGNALS {
        return Err(KError::InvalidInput);
    }
    Ok(())
}

/// Releases a stopped tracee, optionally keeping syscall stops enabled.
fn release(pid: u32, syscall: bool, data: usize) -> KResult<isize> {
    let signal = data as i32;
    valid_signal(signal)?;
    let task = traced_child(pid, true)?;
    kprocess::ptrace::resume(&task, syscall, signal)?;
    Ok(0)
}

/// Releases a stopped tracee and stops tracing it.
fn detach(pid: u32, data: usize) -> KResult<isize> {
    let signal = data as i32;
    valid_signal(signal)?;
    let task = traced_child(pid, true)?;
    kprocess::ptrace::detach(&task, signal)?;
    Ok(0)
}

/// Sets the tracing options of a traced child.
fn set_options(pid: u32, data: usize) -> KResult<isize> {
    let task = traced_child(pid, false)?;
    let options = data as u32;
    if options & !PTRACE_O_TRACESYSGOOD != 0 {
        return Err(KError::InvalidInput);
    }
    task.as_thread()
        .ptrace()
        .set_trace_sysgood(options & PTRACE_O_TRACESYSGOOD != 0);
    Ok(0)
}

/// Copies the stop payload of a parked tracee to the tracer.
fn get_siginfo(pid: u32, data: usize) -> KResult<isize> {
    let task = traced_child(pid, true)?;
    let info = task
        .as_thread()
        .ptrace()
        .last_siginfo()
        .ok_or(KError::InvalidInput)?;
    UserPtr::<posix_types::k_siginfo>::from(data).write_vm(posix_types::k_siginfo::from(info))?;
    Ok(0)
}

/// Reads a word of the tracee's memory, returned as the request result.
///
/// Text and data reads are the same operation: the tracee has one address space.
fn peek(pid: u32, addr: usize) -> KResult<isize> {
    let task = traced_child(pid, true)?;
    let address_space = task.as_thread().process().address_space()?;
    let mut word = [0_u8; core::mem::size_of::<usize>()];
    address_space
        .lock()
        .read(memaddr::VirtAddr::from(addr), &mut word)
        .map_err(|_| KError::Io)?;
    Ok(usize::from_le_bytes(word) as isize)
}

/// Writes a word value into the tracee's memory.
fn poke(pid: u32, addr: usize, data: usize) -> KResult<isize> {
    let task = traced_child(pid, true)?;
    let address_space = task.as_thread().process().address_space()?;
    let word = data.to_le_bytes();
    address_space
        .lock()
        .write(memaddr::VirtAddr::from(addr), &word)?;
    Ok(0)
}

/// Reads the tracee's general-purpose register frame into the tracer's buffer.
///
/// The frame is the tracee's live user register context, published while it runs
/// the user-return loop and stable while it is parked in a stop. The layout is
/// the architecture's `user_pt_regs`: the general registers, then sp, pc, pstate.
#[cfg(target_arch = "aarch64")]
fn get_regs(pid: u32, data: usize) -> KResult<isize> {
    let task = traced_child(pid, true)?;
    let thread = task.as_thread();
    let frame_addr = thread.ptrace().published_regs();
    if frame_addr == 0 {
        return Err(KError::NoSuchProcess);
    }
    // SAFETY: `frame_addr` names the tracee's live user register frame. The
    // tracee is parked in a stop (checked above) and cannot resume until the
    // tracer releases it, so the frame is stable and exclusively readable for
    // the duration of this copy.
    let frame = unsafe { &*(frame_addr as *const khal::uspace::UserContext) };
    let mut regs = [0_u64; 34];
    regs[..31].copy_from_slice(&frame.x);
    regs[31] = frame.sp;
    regs[32] = frame.elr;
    regs[33] = frame.spsr;
    UserPtr::<u64>::from(data).write_vm_slice(&regs)?;
    Ok(0)
}

/// Writes the tracer's buffer into the tracee's general-purpose register frame.
#[cfg(target_arch = "aarch64")]
fn set_regs(pid: u32, data: usize) -> KResult<isize> {
    let task = traced_child(pid, true)?;
    let thread = task.as_thread();
    let frame_addr = thread.ptrace().published_regs();
    if frame_addr == 0 {
        return Err(KError::NoSuchProcess);
    }
    let regs = UserPtr::<[u64; 34]>::from(data).read_vm()?;
    // SAFETY: as in `get_regs`, the parked tracee's frame is stable; the tracer
    // is the only writer while the tracee cannot run, so this exclusive write
    // does not race the tracee.
    let frame = unsafe { &mut *(frame_addr as *mut khal::uspace::UserContext) };
    frame.x.copy_from_slice(&regs[..31]);
    frame.sp = regs[31];
    frame.elr = regs[32];
    frame.spsr = regs[33];
    Ok(0)
}

/// Register-frame access is architecture-specific; other architectures are not
/// covered by this phase.
#[cfg(not(target_arch = "aarch64"))]
fn get_regs(_pid: u32, _data: usize) -> KResult<isize> {
    Err(KError::Unsupported)
}

/// Register-frame access is architecture-specific; other architectures are not
/// covered by this phase.
#[cfg(not(target_arch = "aarch64"))]
fn set_regs(_pid: u32, _data: usize) -> KResult<isize> {
    Err(KError::Unsupported)
}
