#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Run a freestanding x86_64 YARM server far enough to read what it logs.

CI-RESTORE1. `user_log!` is DebugLog (NR 15) in the shipped freestanding build and discards its
text in a hosted one, so a hosted `cargo run` of a server can never show a marker. This builds the
freestanding binary with the user target the QEMU artifacts use, starts it as a traced Linux process
at its own `_start`, and answers its syscalls instead of letting Linux see them:

  NR 15 DebugLog  the text is read from the server's memory and printed;
  NR 0  Yield     the server reached its idle loop: done.

Any other syscall, a fault, an exit, or no Yield in time fails by name. It proves the log output of
a server that needs no peers; it is not a boot.

  run-user-server.py --package PACKAGE --bin BIN     build, then run
  run-user-server.py --elf FILE                      run an existing ELF
"""
import argparse
import ctypes
import json
import os
import platform
import signal
import subprocess
import sys

TARGET = "targets/x86_64-yarm-user-none.json"
TRACEME, SETREGS, GETREGS, KILL, SYSEMU = 0, 13, 12, 8, 31
NR_YIELD, NR_DEBUG_LOG, MAX_LOG = 0, 15, 192
REGS = ("r15 r14 r13 r12 rbp rbx r11 r10 r9 r8 rax rcx rdx rsi rdi orig_rax rip cs eflags rsp ss "
        "fs_base gs_base ds es fs gs").split()


class Regs(ctypes.Structure):
    _fields_ = [(r, ctypes.c_ulonglong) for r in REGS]


def die(msg):
    sys.exit(f"[fail] USER-SERVER: {msg}")


def build(package, binary):
    cmd = ["cargo", "build", "--release", "--target", TARGET, "--no-default-features", "-p", package,
           "--bin", binary, "-Z", "build-std=core,alloc,compiler_builtins", "-Z", "json-target-spec",
           "--message-format=json-render-diagnostics"]
    out = subprocess.run(cmd, stdout=subprocess.PIPE, text=True)
    if out.returncode:
        die(f"building {package}/{binary} failed with status {out.returncode}")
    found = [m["executable"] for m in map(json.loads, out.stdout.splitlines())
             if m.get("reason") == "compiler-artifact" and m.get("executable") and m["target"]["name"] == binary]
    if len(found) != 1:
        die(f"the build named {len(found)} executables for {binary}")
    return found[0]


def run(elf, seconds, limit):
    libc = ctypes.CDLL(None, use_errno=True)
    libc.ptrace.argtypes = [ctypes.c_long, ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p]
    libc.ptrace.restype = ctypes.c_long

    def ptrace(op, pid, data=None):
        if libc.ptrace(op, pid, None, data) == -1:
            die(f"ptrace request {op} failed: {os.strerror(ctypes.get_errno())}")

    pid = os.fork()
    if pid == 0:
        libc.ptrace(TRACEME, 0, None, None)
        try:
            os.execv(elf, [elf])
        except OSError:
            os._exit(127)

    def late(*_):
        os.kill(pid, signal.SIGKILL)
        die(f"{elf} did not reach its idle loop in {seconds} s")

    signal.signal(signal.SIGALRM, late)
    signal.alarm(seconds)
    regs, lines, done = Regs(), 0, False
    _, status = os.waitpid(pid, 0)
    if not os.WIFSTOPPED(status):
        die(f"cannot start {elf}")
    try:
        # `_start` takes its startup arguments in registers: a task id, then no capabilities.
        ptrace(GETREGS, pid, ctypes.byref(regs))
        regs.rdi, regs.rsi, regs.rdx, regs.rcx, regs.r8, regs.r9 = 1, 0, 0, 0, 0, 0
        # It is an ordinary `extern "C"` function, so the stack looks as if it had been called.
        regs.rsp = (regs.rsp & ~0xf) - 8
        ptrace(SETREGS, pid, ctypes.byref(regs))
        for _ in range(limit):
            ptrace(SYSEMU, pid)
            _, status = os.waitpid(pid, 0)
            if not os.WIFSTOPPED(status):
                die(f"{elf} ended (status {status}) before its idle loop")
            ptrace(GETREGS, pid, ctypes.byref(regs))
            if os.WSTOPSIG(status) != signal.SIGTRAP:
                die(f"{elf} took signal {os.WSTOPSIG(status)} at {regs.rip:#x}")
            nr = regs.orig_rax
            if nr == NR_YIELD:
                done = True
                return lines
            if nr != NR_DEBUG_LOG:
                die(f"{elf} issued NR {nr}, which this harness does not answer")
            if not 0 < regs.rsi <= MAX_LOG:
                die(f"DebugLog with length {regs.rsi}")
            with open(f"/proc/{pid}/mem", "rb") as mem:
                mem.seek(regs.rdi)
                print("USER_LOG " + mem.read(regs.rsi).decode("utf-8", "replace"), flush=True)
            lines += 1
            regs.rax = regs.rcx = regs.rdx = regs.r8 = 0
            ptrace(SETREGS, pid, ctypes.byref(regs))
        die(f"{elf} made {limit} syscalls without reaching its idle loop")
    finally:
        signal.alarm(0)
        if done or os.WIFSTOPPED(status):
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--package")
    p.add_argument("--bin")
    p.add_argument("--elf")
    p.add_argument("--timeout", type=int, default=30)
    a = p.parse_args()
    if platform.machine() != "x86_64":
        die(f"needs an x86_64 host, not {platform.machine()}")
    if bool(a.elf) == bool(a.package and a.bin):
        die("give --elf, or --package and --bin")
    elf = a.elf or build(a.package, a.bin)
    if not os.access(elf, os.X_OK):
        die(f"not an executable file: {elf}")
    lines = run(elf, a.timeout, 1000)
    print(f"USER_SERVER_RUN elf={os.path.basename(elf)} log_lines={lines} idle=1 result=ok")


if __name__ == "__main__":
    main()
