#!/usr/bin/env python3
"""Apply the VFS-PERF1 trace gate (commit B) to the worktree given as argv[1]."""
import re
import sys

W = sys.argv[1]


def edit(path, pairs, count=1):
    p = f"{W}/{path}"
    t = open(p).read()
    for old, new in pairs:
        n = t.count(old)
        assert n == count or (count is None and n >= 1), (path, old[:80], n)
        t = t.replace(old, new)
    open(p, "w").write(t)


# 1. user-rt: the gate macro.
edit("crates/yarm-user-rt/src/lib.rs", [(
    """#[doc(hidden)]
pub fn __user_log_emit(""",
    """/// VFS-PERF1 — [`user_log!`] only when `$on` is true. The call sits inside `if $on { … }`, so
/// when `$on` is a constant `false` (an opt-in trace compiled out) neither the arguments are
/// evaluated nor the message formatted, and NR 15 is never entered: the branch is dead code.
#[macro_export]
macro_rules! log_if {
    ($on:expr, $($arg:tt)*) => {{
        if $on {
            $crate::user_log!($($arg)*);
        }
    }};
}

#[doc(hidden)]
pub fn __user_log_emit(""")])

# 2. VFS: the switch and the macro.
edit("crates/yarm-control-plane-servers/src/control_plane/vfs/mod.rs", [(
    """pub mod mount_table;
""",
    """/// VFS-PERF1 — whether VFS's per-request trace is compiled in: the routine success-path markers
/// (receipt, routing, backend forwarding and reply, descriptor open/close and state, grant relay
/// and hold) are opt-in through the `vfs-request-trace` feature. Errors, refusals, lifecycle events
/// and mount administration are always logged. `doc/VFS.md` §3.5.
pub const REQUEST_TRACE: bool = cfg!(feature = "vfs-request-trace");

/// One per-request trace line (VFS-PERF1): `user_log!` behind [`REQUEST_TRACE`]. With the trace
/// off, the arguments are not evaluated and nothing is formatted (`yarm_user_rt::log_if!`).
macro_rules! vfs_trace {
    ($($arg:tt)*) => {
        yarm_user_rt::log_if!($crate::control_plane::vfs::REQUEST_TRACE, $($arg)*)
    };
}

pub mod mount_table;
""")])

# 3. The routine markers go through vfs_trace!.
ROUTINE = ["VFS_FORWARD_CALL op=", "VFS_BACKEND_REPLY op=", "VFS_RECV_GOT_MSG opcode=",
           "VFS_FD_STATE why=", "VFS_GRANT_HELD cap=", "VFS_GRANT_RELEASE cap=", "VFS_ROUTE_LOOKUP path=",
           "VFS_FD_OPEN tgid=", "VFS_FD_CLOSE tgid=", "VFS_FILE_GRANT_RO_RELAY client_fd=",
           "VFS_DIRFD_IGNORED op="]
for path in ("crates/yarm-control-plane-servers/src/control_plane/vfs/service.rs",
             "crates/yarm-control-plane-servers/src/control_plane/vfs/router.rs"):
    p = f"{W}/{path}"
    t = open(p).read()
    n = 0
    for marker in ROUTINE:
        # user_log!( followed (possibly across a newline and spaces) by "MARKER
        pat = re.compile(r"yarm_user_rt::user_log!\((\s*)\"" + re.escape(marker))
        t, k = pat.subn(lambda m: "vfs_trace!(" + m.group(1) + "\"" + marker, t)
        n += k
    open(p, "w").write(t)
    print(path, "converted", n)

# 4. The mode line at VFS startup (always printed) and the router's own use.
edit("crates/yarm-control-plane-servers/src/control_plane/vfs/service.rs", [(
    """pub fn run() {
    yarm_user_rt::user_log!("VFS_SRV_ENTRY");
""",
    """pub fn run() {
    yarm_user_rt::user_log!("VFS_SRV_ENTRY");
    // VFS-PERF1: which trace this image carries, proven once per boot.
    yarm_user_rt::user_log!(
        "VFS_REQUEST_TRACE mode={}",
        if super::REQUEST_TRACE { "on" } else { "off" }
    );
""")])

# 5. Features.
blk = '''# VFS-PERF1 — VFS's per-request trace (default off): receipt, routing, backend forwarding and
# reply, descriptor open/close/state and grant relay lines. The fd, mount, lifetime and read-path
# witnesses grade those lines and build with it; production and the core smokes do not.
vfs-request-trace = []
'''
for p in ("Cargo.toml", "crates/yarm-fs-servers/Cargo.toml", "crates/yarm-driver-servers/Cargo.toml",
          "crates/yarm-control-plane-servers/Cargo.toml"):
    edit(p, [("vfs-perf-witness = [", blk + "vfs-perf-witness = [")])
print("ok")

# 6. The witnesses that grade per-request markers build the trace in (their evidence is unchanged).
NOTE = ("# VFS-PERF1: this witness's grader reads VFS's per-request markers (VFS_FORWARD_CALL, VFS_FD_*,\n"
        "# VFS_ROUTE_LOOKUP, VFS_GRANT_*), which are opt-in since then: every profile builds them in.\n")
edit("scripts/qemu-vfs-fd-witness-smoke.sh", [
    ("  wide)   FEATURES=cap-gen-witness,vfs-correct-witness,vfs-fd-witness; WIDE_ARG=--wide ;;",
     "  wide)   FEATURES=cap-gen-witness,vfs-correct-witness,vfs-fd-witness,vfs-request-trace; WIDE_ARG=--wide ;;"),
    ("  narrow) FEATURES=vfs-correct-witness,vfs-fd-witness; WIDE_ARG= ;;",
     "  narrow) FEATURES=vfs-correct-witness,vfs-fd-witness,vfs-request-trace; WIDE_ARG= ;;"),
    ('case "$PROFILE" in\n  wide)', NOTE + 'case "$PROFILE" in\n  wide)')])
edit("scripts/qemu-vfs-mount-witness-smoke.sh", [
    ("  wide)   FEATURES=cap-gen-witness,vfs-correct-witness,vfs-mount-witness; WIDE_ARG=--wide ;;",
     "  wide)   FEATURES=cap-gen-witness,vfs-correct-witness,vfs-mount-witness,vfs-request-trace; WIDE_ARG=--wide ;;"),
    ("  narrow) FEATURES=vfs-correct-witness,vfs-mount-witness; WIDE_ARG= ;;",
     "  narrow) FEATURES=vfs-correct-witness,vfs-mount-witness,vfs-request-trace; WIDE_ARG= ;;"),
    ('case "$PROFILE" in\n  wide)', NOTE + 'case "$PROFILE" in\n  wide)')])
edit("scripts/qemu-vfs-lifetime-witness-smoke.sh", [
    ("  witness)       FEATURES=vfs-lifetime-witness; EXPECT_RULE= ;;",
     "  witness)       FEATURES=vfs-lifetime-witness,vfs-request-trace; EXPECT_RULE= ;;"),
    ("  nc-keep-relay) FEATURES=vfs-lifetime-witness,vfs-lifetime-nc-keep-relay; EXPECT_RULE=RECLAIM ;;",
     "  nc-keep-relay) FEATURES=vfs-lifetime-witness,vfs-lifetime-nc-keep-relay,vfs-request-trace; EXPECT_RULE=RECLAIM ;;"),
    ("  nc-revoke)     FEATURES=vfs-lifetime-witness,vfs-lifetime-nc-revoke; EXPECT_RULE=SURVIVAL ;;",
     "  nc-revoke)     FEATURES=vfs-lifetime-witness,vfs-lifetime-nc-revoke,vfs-request-trace; EXPECT_RULE=SURVIVAL ;;"),
    ('case "$PROFILE" in\n  witness)', NOTE + 'case "$PROFILE" in\n  witness)')])
print("smokes ok")
