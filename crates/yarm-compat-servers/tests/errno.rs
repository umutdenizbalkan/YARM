// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! The compatibility server's errno policy, against the production library's public surface.
//! Run by scripts/phase5-boundary-gates.sh: the root package's posix-compat profile does not build
//! this crate with its own `posix-compat` feature.

use yarm_compat_servers::yarm_compat_servers::{
    EAGAIN, EINTR, EINVAL, EIO, ENOMEM, ENOSYS, EPERM, ETIMEDOUT, POSIX_COMPAT_ABI_VERSION,
    POSIX_COMPAT_SYSCALL_COUNT, PosixErrno,
};
use yarm_user_rt::syscall::SyscallError;

const ALL: [(PosixErrno, i32, i32); 8] = [
    (PosixErrno::Inval, EINVAL, 22),
    (PosixErrno::Perm, EPERM, 1),
    (PosixErrno::Intr, EINTR, 4),
    (PosixErrno::Again, EAGAIN, 11),
    (PosixErrno::NoMem, ENOMEM, 12),
    (PosixErrno::TimedOut, ETIMEDOUT, 110),
    (PosixErrno::NoSys, ENOSYS, 38),
    (PosixErrno::Io, EIO, 5),
];

fn maps(from: SyscallError, to: PosixErrno, raw: i32) {
    let errno = PosixErrno::from(from);
    assert_eq!(errno, to, "{from:?}");
    assert_eq!(errno.code(), raw, "{from:?}");
    assert_eq!(errno.neg_code(), -(raw as isize), "{from:?}");
}

/// The replier died mid-operation, possibly after side effects: an I/O error, not a retry hint.
#[test]
fn server_died_is_eio() {
    maps(SyscallError::ServerDied, PosixErrno::Io, 5);
}

/// A valid clock without a source or epoch yet: EAGAIN, distinct from an invalid argument.
#[test]
fn unavailable_is_eagain() {
    maps(SyscallError::Unavailable, PosixErrno::Again, 11);
    maps(SyscallError::InvalidArgs, PosixErrno::Inval, 22);
}

#[test]
fn every_other_syscall_error_keeps_its_errno() {
    for (from, to, raw) in [
        (SyscallError::InvalidNumber, PosixErrno::Inval, 22),
        (SyscallError::InvalidArgs, PosixErrno::Inval, 22),
        (SyscallError::InvalidCapability, PosixErrno::Inval, 22),
        (SyscallError::MissingRight, PosixErrno::Perm, 1),
        (SyscallError::WrongObject, PosixErrno::Inval, 22),
        (SyscallError::QueueFull, PosixErrno::NoMem, 12),
        (SyscallError::WouldBlock, PosixErrno::Intr, 4),
        (SyscallError::PageFault, PosixErrno::Inval, 22),
        (SyscallError::TimedOut, PosixErrno::TimedOut, 110),
        (SyscallError::Internal, PosixErrno::NoMem, 12),
    ] {
        maps(from, to, raw);
    }
}

#[test]
fn errno_values_negate_and_round_trip() {
    for (errno, constant, raw) in ALL {
        assert_eq!(constant, raw, "{errno:?}");
        assert_eq!(errno.code(), raw, "{errno:?}");
        assert_eq!(errno.neg_code(), -(raw as isize), "{errno:?}");
        assert_eq!(PosixErrno::from_raw_errno(raw), errno);
    }
    // An unknown number still reads as EINVAL.
    assert_eq!(PosixErrno::from_raw_errno(0), PosixErrno::Inval);
    assert_eq!(PosixErrno::from_raw_errno(9999), PosixErrno::Inval);
}

#[test]
fn abi_numbers_are_unchanged() {
    assert_eq!(SyscallError::ServerDied as usize, 10);
    assert_eq!(SyscallError::Unavailable as usize, 11);
    assert_eq!(POSIX_COMPAT_ABI_VERSION, 1);
    assert_eq!(POSIX_COMPAT_SYSCALL_COUNT, 23);
}
