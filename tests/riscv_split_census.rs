// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! QEMU-SMP2-ACCEPTANCE §3 — behavioural controls for the RISC-V core smoke's retired-set census.
//!
//! The census omitted NR 0 (`Yield`), a default-on retired class since Stage 196G, so any strict
//! core boot of a `riscv64-ipc-reply-timeout-oracle` kernel in which init's oracle lanes actually
//! yielded failed with "serviced a syscall outside the retired set". The correction widens the sum by exactly that one term and pins it:
//! every NR 0 line must be the committed queue-advance disposition with its continuation captured,
//! paired one-to-one on its CPU with the `YIELD_SPLIT_COMMITTED` of the same tid.
//!
//! These tests are behavioural: they extract `riscv64_split_census` from the smoke script and run
//! THAT code with `bash` over fixture logs — the same function the smoke runs on a boot's log.

use std::process::Command;

const SMOKE: &str = include_str!("../scripts/qemu-riscv64-core-smoke.sh");

fn census_fn() -> &'static str {
    let start = SMOKE
        .find("riscv64_split_census() {")
        .expect("the smoke defines riscv64_split_census");
    let end = SMOKE[start..]
        .find("\n# END riscv64_split_census")
        .expect("the census function is closed by its END marker");
    &SMOKE[start..start + end]
}

/// Run the census over `log` under the smoke's own shell options (`set -euo pipefail`, which a
/// command in the census must survive on every log, including one with no matches at all);
/// returns (failures, output).
fn census(log: &str) -> (u32, String) {
    let dir = std::env::temp_dir().join(format!(
        "yarm-riscv-census-{}-{}",
        std::process::id(),
        log.len() ^ log.lines().count() << 16 ^ fnv(log)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("boot.log");
    std::fs::write(&path, log).expect("fixture");
    let script = format!(
        "set -euo pipefail\n{}\nfailures=0\nTERMINAL_FAULT_ORACLE=0\nriscv64_split_census \"$1\"\necho \"FAILURES=$failures\"\n",
        census_fn()
    );
    let out = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .arg("census")
        .arg(&path)
        .output()
        .expect("bash and rg must be available — the smoke itself depends on them");
    let _ = std::fs::remove_dir_all(&dir);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let n = text
        .lines()
        .find_map(|l| l.strip_prefix("FAILURES="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(|| panic!("census did not report: {text}"));
    (n, text)
}

fn fnv(s: &str) -> usize {
    s.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    }) as usize
}

const D: &str = "YARM_LOCK_SPLIT_DISPATCH arch=riscv64";

/// Every retired class of a healthy default boot, in its pinned disposition.
fn healthy() -> String {
    let mut v = vec![
        format!("{D} nr=15 cpu=0 result=ok"),
        format!("{D} nr=10 cpu=0 result=ok"),
        format!("{D} nr=9 cpu=0 result=queue_advance_committed outgoing=3 captured=1"),
        format!("{D} nr=5 cpu=0 result=queue_advance_committed outgoing=3 captured=1"),
        format!("{D} nr=2 cpu=0 result=queue_advance_committed outgoing=4 captured=1"),
        format!("{D} nr=1 cpu=0 result=post_work_committed finalized=1"),
    ];
    v.extend((0..3).map(|_| format!("{D} nr=23 cpu=0 result=ok")));
    v.extend((0..5).map(|_| format!("{D} nr=29 cpu=0 result=ok")));
    v.join("\n") + "\n"
}

/// One oracle-lane yield (timeout-wins: the client waiting for the server's rejected late NR 7),
/// exactly as the bridge prints it.
fn yield_of(tid: u64) -> String {
    format!(
        "USER_LOG tid={tid} msg=IPC_REPLY_TIMEOUT_ORACLE_CLIENT_TIMED_OUT\n\
         RISCV_YIELD_DISPATCH_DEFER_BEGIN cpu=0 outgoing={tid}\n\
         YIELD_SPLIT_COMMITTED cpu=0 tid={tid}\n\
         {D} nr=0 cpu=0 result=queue_advance_committed outgoing={tid} captured=1\n\
         QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu=0 reason=publication_committed\n"
    )
}

#[test]
fn legitimate_nr0_traffic_passes() {
    let (n, out) = census(&(healthy() + &yield_of(1)));
    assert_eq!(n, 0, "{out}");
    assert!(
        out.contains("RISC-V NR 0 (Yield) split dispatches: 1,"),
        "{out}"
    );
    // Two yields in one boot (measured live) are two paired dispatches.
    let (n, out) = census(&(healthy() + &yield_of(1) + &yield_of(1)));
    assert_eq!(n, 0, "{out}");
    // A boot that never yields is still a healthy census (a regression smoke, not a witness).
    let (n, out) = census(&healthy());
    assert_eq!(n, 0, "{out}");
    assert!(out.contains("split dispatches: 0,"), "{out}");
}

#[test]
fn an_unexpected_nr_still_fails() {
    let (n, out) = census(&(healthy() + &yield_of(1) + &format!("{D} nr=3 cpu=0 result=ok\n")));
    assert_eq!(n, 1, "{out}");
    assert!(
        out.contains("serviced a syscall outside the retired set"),
        "{out}"
    );
    assert!(out.contains("nr0=1"), "{out}");
}

#[test]
fn missing_or_inconsistent_nr0_accounting_still_fails() {
    let wrong = |mutate: &dyn Fn(&str) -> String| {
        let (n, out) = census(&(healthy() + &mutate(&yield_of(1))));
        assert!(n >= 1, "accepted:\n{out}");
        assert!(
            out.contains("RISC-V Yield split dispatch is not reconciled"),
            "{out}"
        );
    };
    // A dispatch with no committed yield behind it.
    wrong(&|y| y.replace("YIELD_SPLIT_COMMITTED cpu=0 tid=1\n", ""));
    // A committed yield whose dispatch is missing from the accounting.
    wrong(&|y| {
        y.lines()
            .filter(|l| !l.contains(" nr=0 "))
            .map(|l| format!("{l}\n"))
            .collect()
    });
    // An excess dispatch: two NR 0 lines for one commit.
    wrong(&|y| format!("{y}{D} nr=0 cpu=0 result=queue_advance_committed outgoing=1 captured=1\n"));
    // Another disposition, a lost continuation, another task's dispatch, another CPU's commit.
    wrong(&|y| {
        y.replace(
            "result=queue_advance_committed outgoing=1",
            "result=ok outgoing=1",
        )
    });
    wrong(&|y| y.replace("outgoing=1 captured=1", "outgoing=1 captured=0"));
    wrong(&|y| {
        y.replace(
            "nr=0 cpu=0 result=queue_advance_committed outgoing=1",
            "nr=0 cpu=0 result=queue_advance_committed outgoing=2",
        )
    });
    wrong(&|y| {
        y.replace(
            "YIELD_SPLIT_COMMITTED cpu=0 tid=1",
            "YIELD_SPLIT_COMMITTED cpu=1 tid=1",
        )
    });
}

#[test]
fn the_sum_is_widened_by_exactly_nr0() {
    let f = census_fn();
    // RISCV-STRICT1 adds NR 12 and NR 16, which are 0 in every image but the fd witness (below).
    // STORAGE-TRANSPORT1 adds NR 6 and NR 31, which are 0 in every image but the storage witness.
    assert!(f.contains(
        "riscv_split_nr2 + riscv_split_nr1 + riscv_split_nr23 + riscv_split_nr29 + riscv_split_nr0 + riscv_split_nr12 + riscv_split_nr16 + riscv_split_nr6 + riscv_split_nr31 )); then"
    ));
    for v in ["riscv_split_nr6=0", "riscv_split_nr31=0"] {
        assert_eq!(
            f.matches(v).count(),
            1,
            "{v} is initialized once, before any workload sets it"
        );
    }
    assert_eq!(f.matches("if (( riscv_split_total != ").count(), 1);
    // The smoke runs the census once, on its own boot log.
    assert_eq!(
        SMOKE.matches("\nriscv64_split_census \"$LOGFILE\"").count(),
        1
    );
}

/// AP-SCHED4 §B: a log cut mid-record by the boot's timeout. The cut final record is not counted;
/// every complete record still is, so a complete non-committed record before the cut still fails.
#[test]
fn a_record_cut_by_the_timeout_is_not_counted() {
    let cut = format!("{D} nr=5 cpu=0 result=queue_advance_committ");
    let (n, out) = census(&(healthy() + &yield_of(1) + &cut));
    assert_eq!(n, 0, "{out}");
    // The same record, complete, is counted (and passes as the committed disposition).
    let whole = format!("{D} nr=5 cpu=0 result=queue_advance_committed outgoing=2 captured=1\n");
    let (n, out) = census(&(healthy() + &whole));
    assert_eq!(n, 0, "{out}");
    // A complete early-returned NR 5 before the cut still fails, cut or not.
    let bad = format!("{D} nr=5 cpu=0 result=ok\n");
    let (n, out) = census(&(healthy() + &bad + &cut));
    assert_eq!(n, 1, "{out}");
    assert!(out.contains("IpcRecvTimeout split did not commit"), "{out}");
    // A cut line that is not even a complete class name is not an unexpected class either.
    let (n, out) = census(&(healthy() + &format!("{D} nr=")));
    assert_eq!(n, 0, "{out}");
}

// ------------------------------------------------------------------------------------------------
// RISCV-STRICT1 — the census and registration obligation of the image the smoke actually bound.
//
// The workload is derived from the verified ARTIFACT_BINDING line by
// scripts/riscv64-workload-obligations.py; here it is set directly, as the smoke sets it after the
// derivation, and the derivation itself is exercised on binding lines. The fixtures are verbatim
// extracts of the three strict SMP2 RISC-V boots IPC-D2-RULE1 left open (and of its default core
// boot): scripts/fixtures/riscv-workload/, provenance in each header.

const FIX_CORE: &str = include_str!("../scripts/fixtures/riscv-workload/core.txt");
const FIX_FD: &str = include_str!("../scripts/fixtures/riscv-workload/fd-witness.txt");
const FIX_MOUNT: &str = include_str!("../scripts/fixtures/riscv-workload/mount-witness.txt");
const FIX_LIFE: &str = include_str!("../scripts/fixtures/riscv-workload/lifetime-witness.txt");
const FIX_ST1: &str =
    include_str!("../scripts/fixtures/riscv-workload/storage-transport-witness.txt");
const FIX_VS2: &str = include_str!("../scripts/fixtures/riscv-workload/vm-shared2-witness.txt");
const FIX_VC3: &str = include_str!("../scripts/fixtures/riscv-workload/vm-copyout3-witness.txt");
const FIX_PERF: &str = include_str!("../scripts/fixtures/riscv-workload/vfs-perf-witness.txt");
const HELPER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/scripts/riscv64-workload-obligations.py"
);

fn extract(start: &str, end: &str) -> &'static str {
    let s = SMOKE
        .find(start)
        .unwrap_or_else(|| panic!("the smoke defines {start}"));
    let e = SMOKE[s..]
        .find(end)
        .unwrap_or_else(|| panic!("{start} is closed by {end}"));
    &SMOKE[s..s + e]
}

/// Run `body` (the census or the registration obligation) over `log` as the smoke would for an
/// image of `workload`; returns (failures, output).
fn graded(log: &str, workload: &str, body: &str, call: &str, chain_owed: bool) -> (u32, String) {
    // The smoke derives the workload AND whether the image is the claimed-receiver witness from
    // the verified binding; here both come from `workload` (`vfs-perf-witness+settle` names the
    // settle witness image), and the binding the `perf` obligations read is the one such an image
    // carries.
    let (workload, features) = match workload {
        SETTLE => (PERF, "nr6-settle-witness,vfs-perf-witness"),
        REFUSE => (
            PERF,
            "nc-nr6-waiter-refuse,nr6-settle-witness,vfs-perf-witness",
        ),
        "core" => ("core", "none"),
        w => (w, w),
    };
    graded_bound(log, workload, features, body, call, chain_owed)
}

/// As `graded`, with the binding's features given separately from the workload (RISCV-CENSUS2:
/// a binding that does not derive `workload` must fail).
fn graded_bound(
    log: &str,
    workload: &str,
    features: &str,
    body: &str,
    call: &str,
    chain_owed: bool,
) -> (u32, String) {
    let dir = std::env::temp_dir().join(format!(
        "yarm-riscv-workload-{}-{}-{}",
        std::process::id(),
        workload,
        fnv(log) ^ fnv(call) << 1 ^ fnv(features) << 2
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("boot.log");
    std::fs::write(&path, log).expect("fixture");
    let script = format!(
        "set -euo pipefail\n{body}\nfailures=0\nTERMINAL_FAULT_ORACLE=0\nRISCV_WORKLOAD={workload}\n\
         rv_binding_out='ARTIFACT_BINDING arch=riscv64 kernel_features={features} \
         initramfs_features={features} result=ok'\n\
         RV_SCRIPT_DIR={dir}\nriscv_service_chain_owed={owed}\n{call} \"$1\"\necho \"FAILURES=$failures\"\n",
        dir = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts"),
        owed = u8::from(chain_owed),
    );
    let out = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .arg("graded")
        .arg(&path)
        .output()
        .expect("bash, rg and python3 must be available");
    let _ = std::fs::remove_dir_all(&dir);
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    let n = text
        .lines()
        .find_map(|l| l.strip_prefix("FAILURES="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(|| panic!("no report: {text}"));
    (n, text)
}

fn census_of(log: &str, workload: &str) -> (u32, String) {
    graded(log, workload, census_fn(), "riscv64_split_census", true)
}

fn registration_of(log: &str, workload: &str) -> (u32, String) {
    let f = extract(
        "riscv64_registration_obligation() {",
        "\n# END riscv64_registration_obligation",
    );
    graded(log, workload, f, "riscv64_registration_obligation", true)
}

/// Both of the smoke's workload-dependent checks.
fn smoke_of(log: &str, workload: &str) -> (u32, String) {
    let (a, x) = census_of(log, workload);
    let (b, y) = registration_of(log, workload);
    (a + b, x + &y)
}

fn edit(log: &str, f: impl Fn(&mut Vec<String>)) -> String {
    let mut v: Vec<String> = log.lines().map(str::to_owned).collect();
    f(&mut v);
    v.join("\n") + "\n"
}

fn at(v: &[String], pat: &str) -> usize {
    v.iter()
        .position(|l| l.contains(pat))
        .unwrap_or_else(|| panic!("fixture line {pat}"))
}

const NR16_THREAD: &str = "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=16 cpu=1 result=queue_advance_committed outgoing=10008";
const NR12: &str = "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=12 cpu=0 result=ok";

#[test]
fn each_image_passes_its_own_obligations() {
    for (log, w) in [
        (FIX_CORE, "core"),
        (FIX_FD, "vfs-fd-witness"),
        (FIX_MOUNT, "vfs-mount-witness"),
    ] {
        let (n, out) = smoke_of(log, w);
        assert_eq!(n, 0, "{w}:\n{out}");
        assert!(
            out.contains(&format!("RISCV-STRICT1: workload={w} ")),
            "{out}"
        );
    }
    let (_, out) = census_of(FIX_FD, "vfs-fd-witness");
    assert!(out.contains("nr29_owed=6 nr12=1 nr16=2"), "{out}");
    assert!(
        out.contains("ramfs_b=10007")
            && out.contains("thread=10008")
            && out.contains("fork_child=10009"),
        "{out}"
    );
    let (_, out) = registration_of(FIX_MOUNT, "vfs-mount-witness");
    assert!(
        out.contains("ram_forwards=8") && out.contains("vfs_local_backend="),
        "{out}"
    );
}

/// The ordinary image's checks are exactly what they were: graded as the ordinary core image, the
/// archived witness boots fail exactly as IPC-D2-RULE1 recorded them.
#[test]
fn the_ordinary_core_checks_are_unchanged_and_still_reject_the_witness_images() {
    let (n, out) = smoke_of(FIX_FD, "core");
    assert_eq!(n, 2, "{out}");
    assert!(
        out.contains("SpawnFromMemoryObject split count is 6, expected 5"),
        "{out}"
    );
    assert!(
        out.contains("serviced a syscall outside the retired set"),
        "{out}"
    );
    let (n, out) = smoke_of(FIX_MOUNT, "core");
    assert_eq!(n, 1, "{out}");
    assert!(
        out.contains("required marker missing: VFS_MOUNT_REGISTER_RAMFS_OK"),
        "{out}"
    );
    // An NR 12 or NR 16 in an ordinary image is still outside the retired set.
    let (n, out) = census_of(&(healthy() + &format!("{NR12}\n")), "core");
    assert_eq!(n, 1, "{out}");
    assert!(out.contains("outside the retired set"), "{out}");
    // The ordinary image still owes the registration marker.
    let (n, out) = registration_of(
        &edit(FIX_CORE, |v| {
            v.retain(|l| !l.contains("VFS_MOUNT_REGISTER_RAMFS_OK"))
        }),
        "core",
    );
    assert_eq!(n, 1, "{out}");
    // The fd witness uses the ordinary registration too, so it still owes the marker.
    let (n, out) = registration_of(
        &edit(FIX_FD, |v| {
            v.retain(|l| !l.contains("VFS_MOUNT_REGISTER_RAMFS_OK"))
        }),
        "vfs-fd-witness",
    );
    assert_eq!(n, 1, "{out}");
}

#[test]
fn a_witness_profile_on_the_wrong_image_fails() {
    for (log, w) in [
        (FIX_CORE, "vfs-fd-witness"),
        (FIX_MOUNT, "vfs-fd-witness"),
        (FIX_CORE, "vfs-mount-witness"),
        (FIX_FD, "vfs-mount-witness"),
    ] {
        let (n, out) = smoke_of(log, w);
        assert!(n >= 1, "{w} accepted another image:\n{out}");
    }
    let (n, out) = census_of(FIX_CORE, "vfs-fd-witness");
    assert!(
        n >= 2 && out.contains("split count is 5, expected 6"),
        "{out}"
    );
    let (n, out) = census_of(FIX_CORE, "no-such-workload");
    assert!(n >= 1 && out.contains("unknown workload"), "{out}");
}

#[test]
fn the_fd_witness_spawn_census_is_exact() {
    // The second ramfs's spawn missing (its NR 29 dispatch and its SPAWN_FROM_MO_OK).
    let missing = edit(FIX_FD, |v| {
        let s = at(v, "SPAWN_FROM_MO_OK image_id=11 spawned_tid=10007");
        v.remove(s);
        let d = v
            .iter()
            .rposition(|l| l.starts_with("YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=29 "))
            .unwrap();
        v.remove(d);
    });
    let (n, out) = census_of(&missing, "vfs-fd-witness");
    assert!(
        n >= 2 && out.contains("split count is 5, expected 6") && out.contains("SPAWN:"),
        "{out}"
    );
    // One spawn too many.
    let extra = FIX_FD.to_owned()
        + "SPAWN_FROM_MO_OK image_id=11 spawned_tid=10011\n\
           YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=29 cpu=0 result=ok\n";
    let (n, out) = census_of(&extra, "vfs-fd-witness");
    assert!(
        n >= 2 && out.contains("split count is 7, expected 6"),
        "{out}"
    );
    // The sixth spawn is not the second ramfs: the right count, another task.
    let other = edit(FIX_FD, |v| {
        let s = at(v, "SPAWN_FROM_MO_OK image_id=11 spawned_tid=10007");
        v[s] = v[s].replace("spawned_tid=10007", "spawned_tid=10012");
    });
    let (n, out) = census_of(&other, "vfs-fd-witness");
    assert_eq!(n, 1, "{out}");
    assert!(
        out.contains("not the ordinary ramfs 10006 and the second ramfs 10007"),
        "{out}"
    );
}

#[test]
fn an_unrelated_dispatch_fails_even_at_the_right_total() {
    // NR 16 replaced by NR 3, same disposition, same total.
    let sub = edit(FIX_FD, |v| {
        let i = at(v, NR16_THREAD);
        v[i] = v[i].replace(" nr=16 ", " nr=3 ");
    });
    let (n, out) = census_of(&sub, "vfs-fd-witness");
    assert!(n >= 2, "{out}");
    assert!(
        out.contains("outside the retired set")
            && out.contains("fd-witness workload is not reconciled"),
        "{out}"
    );
    // NR 12 replaced by another non-switching class, same total.
    let sub = edit(FIX_FD, |v| {
        let i = at(v, NR12);
        v[i] = v[i].replace(" nr=12 ", " nr=13 ");
    });
    let (n, out) = census_of(&sub, "vfs-fd-witness");
    assert!(n >= 2 && out.contains("FORK:"), "{out}");
    // An NR 12 swapped for an NR 16 of the thread: both counts wrong, total right.
    let swap = edit(FIX_FD, |v| {
        let i = at(v, NR12);
        let j = at(v, NR16_THREAD);
        v[i] = v[j].clone();
    });
    let (n, out) = census_of(&swap, "vfs-fd-witness");
    assert!(
        n >= 1 && out.contains("FORK:") && out.contains("EXIT:"),
        "{out}"
    );
}

#[test]
fn a_wrong_task_or_disposition_fails() {
    let cases: [(&str, &str, &str, &str); 7] = [
        (
            "exit of another task",
            NR16_THREAD,
            "outgoing=10008",
            "outgoing=10005",
        ),
        (
            "an exiting frame captured",
            NR16_THREAD,
            "captured=0",
            "captured=1",
        ),
        (
            "exit as an early return",
            NR16_THREAD,
            "result=queue_advance_committed outgoing=10008 captured=0 committed=0 a0=0",
            "result=ok",
        ),
        (
            "fork with a handled error",
            NR12,
            "result=ok",
            "result=handled_err code=3",
        ),
        (
            "fork by another parent",
            "FORK_TXN_COMMITTED parent_tid=1 ",
            "parent_tid=1 ",
            "parent_tid=10002 ",
        ),
        (
            "exit deferred on another CPU",
            "exit_current_task_switch_required tid=10009",
            "cpu=1",
            "cpu=0",
        ),
        (
            "exit with a non-zero code",
            "EXIT_TASK_CLAIM_RETIRED tid=10008",
            "code=0",
            "code=9",
        ),
    ];
    for (why, pat, a, b) in cases {
        let log = edit(FIX_FD, |v| {
            let i = at(v, pat);
            v[i] = v[i].replacen(a, b, 1);
        });
        let (n, out) = census_of(&log, "vfs-fd-witness");
        assert!(n >= 1, "{why} accepted:\n{out}");
        assert!(
            out.contains("fd-witness workload is not reconciled"),
            "{why}:\n{out}"
        );
    }
}

#[test]
fn the_mount_witness_owes_its_publication_capability_and_bytes() {
    let cases: [(&str, Box<dyn Fn(&mut Vec<String>)>); 5] = [
        (
            "no /ram publication",
            Box::new(|v| v.retain(|l| !l.contains("VFS_MOUNT_PUBLISHED prefix=/ram "))),
        ),
        (
            "the sender's number published",
            Box::new(|v| {
                let i = at(v, "VFS_MOUNT_PUBLISHED prefix=/ram ");
                let s = v[i]
                    .split("sender_local_cap=")
                    .nth(1)
                    .unwrap()
                    .split(' ')
                    .next()
                    .unwrap()
                    .to_owned();
                let l = v[i]
                    .split("vfs_local_cap=")
                    .nth(1)
                    .unwrap()
                    .split(' ')
                    .next()
                    .unwrap()
                    .to_owned();
                v[i] = v[i].replace(&format!("vfs_local_cap={l}"), &format!("vfs_local_cap={s}"));
            }),
        ),
        (
            "a /ram/ forward on another capability",
            Box::new(|v| {
                let i = at(v, "VFS_FORWARD_CALL op=11 target=/ram/");
                v[i] = v[i].replace("send_cap=", "send_cap=7");
            }),
        ),
        (
            "a short read",
            Box::new(|v| v.retain(|l| !l.contains("msg=VC1B_DATA k=1 "))),
        ),
        (
            "the ordinary registration in a mount image",
            Box::new(|v| {
                v.push("USER_LOG tid=1 msg=VFS_MOUNT_REGISTER_RAMFS_OK prefix=/ram".to_owned());
            }),
        ),
    ];
    for (why, f) in cases {
        let (n, out) = registration_of(&edit(FIX_MOUNT, f), "vfs-mount-witness");
        assert_eq!(n, 1, "{why}:\n{out}");
        assert!(
            out.contains("mount-witness registration evidence is incomplete"),
            "{why}:\n{out}"
        );
    }
    // Its census is the ordinary one.
    let (n, out) = census_of(FIX_MOUNT, "vfs-mount-witness");
    assert_eq!(n, 0, "{out}");
}

/// The workload comes from the bound artifacts, never from a caller.
#[test]
fn the_workload_is_derived_from_the_artifact_binding() {
    let bind = |k: &str, i: &str, r: &str| {
        format!(
            "ARTIFACT_BINDING arch=riscv64 kernel=build-riscv64/yarm-riscv64.bin kernel_sha256=x \
             kernel_features={k} kernel_resolved_features={k} kernel_nofp=pass kernel_cargo=c:fresh=0 \
             initramfs=build-riscv64/initramfs-core.cpio initramfs_sha256=y initramfs_features={i} \
             initramfs_compile_env=none source=clean:z required=none result={r}"
        )
    };
    let fd = "cap-gen-witness,vfs-correct-witness,vfs-fd-witness";
    let mount = "cap-gen-witness,vfs-correct-witness,vfs-mount-witness";
    for (k, i, r, want) in [
        ("none", "none", "ok", Some("core")),
        (fd, fd, "ok", Some("vfs-fd-witness")),
        (
            "vfs-correct-witness,vfs-fd-witness",
            "vfs-correct-witness,vfs-fd-witness",
            "ok",
            Some("vfs-fd-witness"),
        ),
        (mount, mount, "ok", Some("vfs-mount-witness")),
        (
            "vfs-correct-witness",
            "vfs-correct-witness",
            "ok",
            Some("core"),
        ),
        ("none", fd, "ok", None),
        (mount, "none", "ok", None),
        (
            "vfs-fd-witness,vfs-mount-witness",
            "vfs-fd-witness,vfs-mount-witness",
            "ok",
            None,
        ),
        (fd, fd, "fail", None),
    ] {
        let out = Command::new("python3")
            .args(["-I", HELPER, "profile", "--binding", &bind(k, i, r)])
            .output()
            .expect("python3");
        let text = String::from_utf8_lossy(&out.stdout);
        match want {
            Some(w) => {
                assert!(out.status.success(), "{k} / {i}: {text}");
                assert_eq!(text.trim(), format!("RISCV_WORKLOAD profile={w}"));
            }
            None => assert!(
                !out.status.success() && text.contains("[fail]"),
                "{k} / {i} / {r}: {text}"
            ),
        }
    }
    // The smoke derives it from its own binding output, after the binding check, before it boots,
    // and refuses a witness image in the terminal-fault cell.
    for needle in [
        "python3 -I \"$RV_SCRIPT_DIR/riscv64-workload-obligations.py\" profile \\",
        "--binding \"$(grep -m1 '^ARTIFACT_BINDING ' <<<\"$rv_binding_out\" || true)\")\" || {",
        "RISCV_WORKLOAD=\"${rv_workload_out##*profile=}\"",
        "the terminal-fault cell cannot run the $RISCV_WORKLOAD image",
    ] {
        assert_eq!(SMOKE.matches(needle).count(), 1, "{needle}");
    }
    let derive = SMOKE
        .find("RISCV_WORKLOAD=\"${rv_workload_out##*profile=}\"")
        .unwrap();
    assert!(SMOKE.find("(( rv_binding_rc == 0 )) || exit 1").unwrap() < derive);
    assert!(derive < SMOKE.find("-kernel \"$KERNEL_IMAGE\"").unwrap());
    assert_eq!(
        SMOKE.matches("RISCV_WORKLOAD=").count(),
        1,
        "the workload is assigned once, by the derivation"
    );
}

/// The terminal-fault cell's expectations are untouched: no spawn chain is owed there, whatever
/// the image, and the census's switching-disposition checks still run.
#[test]
fn the_terminal_fault_cell_still_owes_no_spawn_chain() {
    let no_chain: String = healthy()
        .lines()
        .filter(|l| !l.contains(" nr=23 ") && !l.contains(" nr=29 "))
        .map(|l| format!("{l}\n"))
        .collect();
    let (n, out) = graded(
        &no_chain,
        "core",
        census_fn(),
        "riscv64_split_census",
        false,
    );
    assert_eq!(n, 0, "{out}");
    let (n, out) = graded(
        &healthy(),
        "core",
        census_fn(),
        "riscv64_split_census",
        false,
    );
    assert_eq!(
        n, 2,
        "a chain in the terminal-fault cell still fails:\n{out}"
    );
}

#[test]
fn a_workload_its_binding_does_not_derive_fails() {
    // RISCV-CENSUS2: the verified binding is the authority; the census refuses a workload the
    // binding does not derive, even on the image's own evidence.
    for (log, w, features) in [
        (FIX_PERF, PERF, "none"),
        (FIX_PERF, PERF, "vfs-perf-witness,vfs-fd-witness"),
        (FIX_FD, "vfs-fd-witness", "vfs-perf-witness"),
        (FIX_PERF, "core", "vfs-perf-witness"),
    ] {
        let (n, out) = graded_bound(log, w, features, census_fn(), "riscv64_split_census", true);
        assert!(
            n >= 1 && out.contains("BINDING:"),
            "{w} on {features}:\n{out}"
        );
    }
    let (n, out) = graded_bound(
        FIX_PERF,
        PERF,
        PERF,
        census_fn(),
        "riscv64_split_census",
        true,
    );
    assert_eq!(n, 0, "{out}");
}

#[test]
fn the_obligations_helper_self_test_passes() {
    let out = Command::new("python3")
        .args(["-I", HELPER, "--self-test"])
        .output()
        .expect("python3");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .contains("RISCV_WORKLOAD_OBLIGATIONS_SELF_TEST result=ok")
    );
}

// ── VFS-LIFETIME1: the lifetime witness's census ─────────────────────────────────────────────

const NR29_REFUSED: &str =
    "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=29 cpu=0 result=handled_err code=2";

#[test]
fn vl1_the_lifetime_image_passes_its_own_obligations() {
    let (n, out) = smoke_of(FIX_LIFE, "vfs-lifetime-witness");
    assert_eq!(n, 0, "{out}");
    assert!(
        out.contains("RISCV-STRICT1: workload=vfs-lifetime-witness nr29_owed=10 nr12=1 nr16=1"),
        "{out}"
    );
    assert!(
        out.contains("nr29_refused=1") && out.contains("fork_child="),
        "{out}"
    );
}

#[test]
fn vl1_the_lifetime_image_fails_as_any_other_image() {
    for w in ["core", "vfs-fd-witness", "vfs-mount-witness"] {
        let (n, out) = census_of(FIX_LIFE, w);
        assert!(n > 0, "the lifetime boot passed as {w}:\n{out}");
    }
    for (log, w) in [(FIX_CORE, "core"), (FIX_FD, "vfs-fd-witness")] {
        let (n, out) = census_of(log, "vfs-lifetime-witness");
        assert!(n > 0, "the {w} boot passed as the lifetime image:\n{out}");
    }
}

#[test]
fn vl1_the_one_refused_spawn_is_owed_exactly_and_only_as_the_fixture_use() {
    // A second refusal, a refusal with another error, and a refused spawn that is not PM's
    // image-14 use each fail, even where the totals still add up.
    let twice = edit(FIX_LIFE, |v| {
        let i = at(v, NR29_REFUSED);
        let line = v[i].clone();
        v.insert(i, line);
    });
    assert!(census_of(&twice, "vfs-lifetime-witness").0 > 0);
    let other = edit(FIX_LIFE, |v| {
        let i = at(v, NR29_REFUSED);
        v[i] = v[i].replace("code=2", "code=9");
    });
    assert!(census_of(&other, "vfs-lifetime-witness").0 > 0);
    let unattributed = edit(FIX_LIFE, |v| {
        let i = at(v, "VL1_GRANT_USE tid=3 image_id=14 ");
        v.remove(i);
    });
    assert!(census_of(&unattributed, "vfs-lifetime-witness").0 > 0);
    let lost_launch = edit(FIX_LIFE, |v| {
        let i = at(v, "msg=VL1_CYCLE label=success_2 ");
        v.remove(i);
    });
    assert!(census_of(&lost_launch, "vfs-lifetime-witness").0 > 0);
    let stray_exit = edit(FIX_LIFE, |v| {
        let i = at(v, "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=16 ");
        v[i] = v[i].replace("outgoing=", "outgoing=9");
    });
    assert!(census_of(&stray_exit, "vfs-lifetime-witness").0 > 0);
}

// ── STORAGE-TRANSPORT1: the storage transport witness's census ───────────────────────────────

const ST1: &str = "storage-transport-witness";

#[test]
fn st1_the_storage_image_passes_its_own_obligations() {
    let (n, out) = smoke_of(FIX_ST1, ST1);
    assert_eq!(n, 0, "{out}");
    assert!(
        out.contains("RISCV-STRICT1: workload=storage-transport-witness nr29_owed=7 nr12=1 nr16=1"),
        "{out}"
    );
    assert!(
        out.contains("RISCV_WORKLOAD_OBLIGATIONS workload=storage-transport-witness result=ok"),
        "{out}"
    );
}

#[test]
fn st1_the_storage_image_fails_as_any_other_image() {
    for w in [
        "core",
        "vfs-fd-witness",
        "vfs-mount-witness",
        "vfs-lifetime-witness",
    ] {
        let (n, out) = census_of(FIX_ST1, w);
        assert!(n > 0, "the storage boot passed as {w}:\n{out}");
    }
    for (log, w) in [(FIX_CORE, "core"), (FIX_LIFE, "vfs-lifetime-witness")] {
        let (n, out) = census_of(log, ST1);
        assert!(n > 0, "the {w} boot passed as the storage image:\n{out}");
    }
}

#[test]
fn st1_each_replacement_spawn_and_the_owner_fork_are_owed_exactly() {
    // A replacement that did not happen, a replacement of the wrong image, an extra spawn, and a
    // fork or exit that is not the owner child's each fail, even where a total still adds up.
    let lost = edit(FIX_ST1, |v| {
        let i = at(v, "msg=ST1_BACKEND_REPLACE new_tid=");
        v.remove(i);
    });
    assert!(census_of(&lost, ST1).0 > 0);
    let wrong_image = edit(FIX_ST1, |v| {
        let t = v[at(v, "msg=ST1_CACHE_REPLACE new_tid=")]
            .split("new_tid=")
            .nth(1)
            .and_then(|x| x.split_whitespace().next())
            .expect("new_tid")
            .to_owned();
        let i = at(v, &format!("SPAWN_FROM_MO_OK image_id=8 spawned_tid={t}"));
        v[i] = v[i].replace("image_id=8", "image_id=11");
    });
    assert!(census_of(&wrong_image, ST1).0 > 0);
    let extra = edit(FIX_ST1, |v| {
        let i = at(v, "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=29 ");
        let line = v[i].clone();
        v.insert(i, line);
    });
    assert!(census_of(&extra, ST1).0 > 0);
    let stray_exit = edit(FIX_ST1, |v| {
        let i = at(v, "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=16 ");
        v[i] = v[i].replace("outgoing=", "outgoing=9");
    });
    assert!(census_of(&stray_exit, ST1).0 > 0);
    let failed = edit(FIX_ST1, |v| {
        let i = at(v, "msg=ST1_WITNESS_DONE ok=1");
        v[i] = v[i].replace("ok=1", "ok=0");
    });
    assert!(census_of(&failed, ST1).0 > 0);
}

#[test]
fn st1_an_nr6_or_nr31_dispatch_in_another_image_still_fails() {
    for (nr, line) in [
        (
            "6",
            "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=6 cpu=0 result=post_work_committed finalized=0",
        ),
        (
            "31",
            "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=31 cpu=0 result=ok",
        ),
    ] {
        for (log, w) in [(FIX_CORE, "core"), (FIX_LIFE, "vfs-lifetime-witness")] {
            let with = edit(log, |v| v.push(line.to_owned()));
            let (n, out) = census_of(&with, w);
            assert!(n > 0, "an NR {nr} dispatch passed in the {w} image:\n{out}");
        }
    }
}

// ── VM-SHARED2: the fork-exclusion witness's census ──────────────────────────────────────────

const VS2: &str = "vm-shared2-witness";

#[test]
fn vs2_the_fork_exclusion_image_passes_its_own_obligations_and_no_others() {
    let (n, out) = smoke_of(FIX_VS2, VS2);
    assert_eq!(n, 0, "{out}");
    assert!(
        out.contains("RISCV_WORKLOAD_OBLIGATIONS workload=vm-shared2-witness result=ok"),
        "{out}"
    );
    for w in [
        "core",
        "vfs-fd-witness",
        "vfs-lifetime-witness",
        "storage-transport-witness",
    ] {
        let (n, out) = census_of(FIX_VS2, w);
        assert!(n > 0, "the fork-exclusion boot passed as {w}:\n{out}");
    }
    for (log, w) in [(FIX_CORE, "core"), (FIX_ST1, "storage-transport-witness")] {
        let (n, out) = census_of(log, VS2);
        assert!(
            n > 0,
            "the {w} boot passed as the fork-exclusion image:\n{out}"
        );
    }
}

#[test]
fn vs2_each_fork_refusal_exit_reap_and_the_one_fault_are_owed_exactly() {
    type Edit = fn(&mut Vec<String>);
    let cases: [(&str, &str, Edit); 9] = [
        ("a second fault", "FAULT:", |v| {
            let i = at(v, "PAGE_FAULT_UNHANDLED ");
            let l = v[i].clone();
            v.insert(i, l);
        }),
        ("no fault", "FAULT:", |v| {
            let i = at(v, "PAGE_FAULT_UNHANDLED ");
            v.remove(i);
        }),
        ("a fault elsewhere", "FAULT:", |v| {
            let i = at(v, "PAGE_FAULT_UNHANDLED ");
            v[i] = v[i].replace("addr=0x3a101000", "addr=0x0");
        }),
        ("a fault of another task", "FAULT:", |v| {
            let i = at(v, "PAGE_FAULT_UNHANDLED ");
            v[i] = v[i].replace("tid=1", "tid=7");
        }),
        ("a refusal without its unwind", "FORK:", |v| {
            let i = at(v, "FORK_TXN_UNWOUND");
            v.remove(i);
        }),
        ("a refused fork that was committed", "FORK:", |v| {
            let i = at(v, "FORK_TXN_COMMITTED ");
            let l = v[i].clone();
            v.insert(i, l);
        }),
        ("a child reaped twice", "REAP:", |v| {
            let i = at(v, "msg=PM_ST1_REAP_EXITED_CHILD ");
            let l = v[i].clone();
            v.insert(i, l);
        }),
        ("an exit lost", "EXIT", |v| {
            let i = at(v, "EXIT_TASK_CLAIM_RETIRED ");
            v.remove(i);
        }),
        ("a witness that failed", "WITNESS:", |v| {
            let i = at(v, "msg=VS2_DONE ok=1");
            v[i] = v[i].replace("ok=1", "ok=0");
        }),
    ];
    for (what, rule, f) in cases {
        let (n, out) = census_of(&edit(FIX_VS2, f), VS2);
        assert!(
            n > 0 && out.contains(&format!("obligation: {rule}")),
            "{what} was not refused by {rule}\n{out}"
        );
    }
}

/// The core smoke's blanket reject of an unhandled page fault is lifted for this one image, whose
/// census owes exactly one; in every other image it stands.
#[test]
fn vs2_the_fault_reject_is_lifted_for_this_image_only() {
    let line = r#"if [[ "${RISCV_WORKLOAD:-core}" == "vm-shared2-witness" && "$pat" == 'PAGE_FAULT_UNHANDLED' ]]; then"#;
    assert_eq!(SMOKE.matches(line).count(), 1);
    assert_eq!(SMOKE.matches("vm-shared2-witness").count(), 1);
}

// ── VM-COPYOUT3: deliveries into a sleeping receiver ─────────────────────────────────────────

const VC3: &str = "vm-copyout3-witness";

#[test]
fn vc3_the_parked_delivery_image_passes_its_own_obligations_and_no_others() {
    let (n, out) = smoke_of(FIX_VC3, VC3);
    assert_eq!(n, 0, "{out}");
    assert!(
        out.contains("RISCV_WORKLOAD_OBLIGATIONS workload=vm-copyout3-witness result=ok"),
        "{out}"
    );
    for w in ["core", VS2, "storage-transport-witness"] {
        let (n, out) = census_of(FIX_VC3, w);
        assert!(n > 0, "the parked-delivery boot passed as {w}:\n{out}");
    }
    for (log, w) in [(FIX_CORE, "core"), (FIX_VS2, VS2)] {
        let (n, out) = census_of(log, VC3);
        assert!(
            n > 0,
            "the {w} boot passed as the parked-delivery image:\n{out}"
        );
    }
    type Edit = fn(&mut Vec<String>);
    let cases: [(&str, &str, Edit); 5] = [
        ("a page fault", "FAULT:", |v| {
            let i = at(v, "msg=VS2_DONE ok=1");
            v.insert(
                i,
                "PAGE_FAULT_UNHANDLED tid=10012 addr=0x3a101000".to_string(),
            );
        }),
        ("the sibling's fork as another's", "WITNESS:", |v| {
            let i = at(v, "msg=VS2_PARK_FORK ");
            v[i] = v[i].replace("tid=10011 ", "tid=10012 ");
        }),
        ("a child reaped twice", "REAP:", |v| {
            let i = at(v, "msg=PM_ST1_REAP_EXITED_CHILD ");
            let l = v[i].clone();
            v.insert(i, l);
        }),
        ("an exit lost", "EXIT", |v| {
            let i = at(v, "EXIT_TASK_CLAIM_RETIRED ");
            v.remove(i);
        }),
        ("a witness that failed", "WITNESS:", |v| {
            let i = at(v, "msg=VS2_DONE ok=1");
            v[i] = v[i].replace("ok=1", "ok=0");
        }),
    ];
    for (what, rule, f) in cases {
        let (n, out) = census_of(&edit(FIX_VC3, f), VC3);
        assert!(
            n > 0 && out.contains(&format!("obligation: {rule}")),
            "{what} was not refused by {rule}\n{out}"
        );
    }
}

// ── VFS-PERF1: the VFS benchmark's census ─────────────────────────────────────────────────────

const PERF: &str = "vfs-perf-witness";

#[test]
fn vp1_the_benchmark_image_passes_its_own_obligations() {
    let (n, out) = smoke_of(FIX_PERF, PERF);
    assert_eq!(n, 0, "{out}");
    assert!(
        out.contains("RISCV-STRICT1: workload=vfs-perf-witness nr29_owed=9 nr12=0 nr16=0 nr6=3"),
        "{out}"
    );
    assert!(
        out.contains("RISCV_WORKLOAD_OBLIGATIONS workload=vfs-perf-witness result=ok"),
        "{out}"
    );
}

#[test]
fn vp1_the_benchmark_image_fails_as_any_other_image() {
    for w in [
        "core",
        "vfs-fd-witness",
        "vfs-mount-witness",
        "vfs-lifetime-witness",
        "storage-transport-witness",
    ] {
        let (n, out) = census_of(FIX_PERF, w);
        assert!(n > 0, "the benchmark boot passed as {w}:\n{out}");
    }
    for (log, w) in [(FIX_CORE, "core"), (FIX_ST1, "storage-transport-witness")] {
        let (n, out) = census_of(log, PERF);
        assert!(n > 0, "the {w} boot passed as the benchmark image:\n{out}");
    }
}

#[test]
fn vp1_each_spawn_and_delivery_is_owed_exactly() {
    // A client spawned from another image, an extra spawn, a delivery line without its route
    // record and a parked call each fail, even where a total still adds up.
    let wrong_image = edit(FIX_PERF, |v| {
        let t = v[at(v, "msg=VP1_CLIENT idx=2 ")]
            .split("tid=")
            .nth(2)
            .and_then(|x| x.split_whitespace().next())
            .expect("the client's tid")
            .to_owned();
        let i = at(v, &format!("SPAWN_FROM_MO_OK image_id=11 spawned_tid={t}"));
        v[i] = v[i].replace("image_id=11", "image_id=8");
    });
    assert!(census_of(&wrong_image, PERF).0 > 0);
    let extra = edit(FIX_PERF, |v| {
        let i = at(v, "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=29 ");
        let line = v[i].clone();
        v.insert(i, line);
    });
    assert!(census_of(&extra, PERF).0 > 0);
    let orphan = edit(FIX_PERF, |v| {
        let i = at(v, "IPCCALL_DELIVER_SPLIT_OK ");
        v.remove(i);
    });
    assert!(census_of(&orphan, PERF).0 > 0);
    let parked = edit(FIX_PERF, |v| {
        v.push(
            "IPCCALL_PARK_SPLIT_PUBLISHED tid=10009 endpoint=4 endpoint_generation=1 reply_cap=9 \
             record_index=4 record_generation=1 result=blocking_publication_pending"
                .to_owned(),
        );
    });
    assert!(census_of(&parked, PERF).0 > 0);
    let failed = edit(FIX_PERF, |v| {
        let i = at(v, "msg=VP1_SEAL result=ok");
        v[i] = v[i].replace("result=ok", "result=fail");
    });
    assert!(census_of(&failed, PERF).0 > 0);
}

// ── VFS-RING1 recovery: the claimed-receiver witness's settle thread ─────────────────────────
//
// The witness's second caller runs on a thread its client spawns, and that thread exits once.
// qual-3r's strict RISC-V T_settle boot failed CORE only because the `perf` obligations owed no
// such NR 16. The fixture is an extract of that archived boot (provenance in its header); its
// thread's TID is that boot's, never a constant of the rule.

const SETTLE: &str = "vfs-perf-witness+settle";
const FIX_SETTLE: &str =
    include_str!("../scripts/fixtures/riscv-workload/vfs-perf-settle-witness.txt");

/// The settle thread init names in the fixture (`VR1_SETTLE_PAIR_SECOND ... thread=T`).
fn settle_thread(log: &str) -> String {
    let rec: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("msg=VR1_SETTLE_PAIR_SECOND "))
        .collect();
    assert_eq!(rec.len(), 1, "the fixture names one settle thread");
    rec[0]
        .split("thread=")
        .nth(1)
        .and_then(|x| x.split_whitespace().next())
        .expect("thread=T")
        .to_owned()
}

#[test]
fn ring_settle_the_witness_image_owes_its_settle_thread_exit() {
    let (n, out) = smoke_of(FIX_SETTLE, SETTLE);
    assert_eq!(n, 0, "{out}");
    let t = settle_thread(FIX_SETTLE);
    assert!(out.contains(&format!("settle_thread={t}")), "{out}");
    assert!(out.contains("settle_witness=1"), "{out}");
    assert!(
        out.contains("RISCV_WORKLOAD_OBLIGATIONS workload=vfs-perf-witness result=ok"),
        "{out}"
    );
}

#[test]
fn ring_settle_each_wrong_settle_exit_fails() {
    let t = settle_thread(FIX_SETTLE);
    // The thread's one NR 16 dispatch, exactly: the thread dispatches other syscalls first (its
    // futex wait, yields, receives), each also `queue_advance_committed outgoing=T`.
    let exit16 = |v: &Vec<String>| {
        let hits: Vec<usize> = v
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                l.starts_with("YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=16 ")
                    && l.contains(&format!(" outgoing={t} "))
            })
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            hits.len(),
            1,
            "the fixture has one NR 16 by the settle thread {t}"
        );
        hits[0]
    };
    let fails = |log: &str, rule: &str, why: &str| {
        let (n, out) = census_of(log, SETTLE);
        assert!(n > 0, "{why} passed:\n{out}");
        assert!(out.contains(rule), "{why} did not fail {rule}:\n{out}");
    };
    // The thread's NR 16 missing.
    let missing = edit(FIX_SETTLE, |v| {
        let i = exit16(v);
        v.remove(i);
    });
    fails(&missing, "SETTLE_EXIT", "a missing settle exit");
    // A second NR 16 by the thread.
    let duplicate = edit(FIX_SETTLE, |v| {
        let i = exit16(v);
        let line = v[i].clone();
        v.insert(i + 1, line);
    });
    fails(&duplicate, "SETTLE_EXIT", "a duplicate settle exit");
    // The right total, but the extra NR 16 by another TID (the thread's exit records stay).
    let wrong_tid = edit(FIX_SETTLE, |v| {
        let i = exit16(v);
        v[i] = v[i].replace(&format!("outgoing={t} "), "outgoing=10099 ");
    });
    fails(
        &wrong_tid,
        "SETTLE_EXIT",
        "the right total with the wrong TID",
    );
    // Its exit records: a nonzero exit code, and no exit claim at all.
    let code = edit(FIX_SETTLE, |v| {
        let i = at(v, &format!("EXIT_TASK_CLAIM_RETIRED tid={t} "));
        v[i] = v[i].replace("code=0", "code=1");
    });
    fails(&code, "SETTLE_EXIT", "a nonzero exit code");
    let unclaimed = edit(FIX_SETTLE, |v| {
        let i = at(v, &format!("EXIT_TASK_CLAIM_RETIRED tid={t} "));
        v.remove(i);
    });
    fails(&unclaimed, "SETTLE_EXIT", "no exit claim");
    // No VR1_SETTLE_PAIR_SECOND, or one that did not spawn its thread: the exit is owed by no one.
    let unnamed = edit(FIX_SETTLE, |v| {
        let i = at(v, "msg=VR1_SETTLE_PAIR_SECOND ");
        v.remove(i);
    });
    fails(&unnamed, "SETTLE_EXIT", "no settle record");
    let unspawned = edit(FIX_SETTLE, |v| {
        let i = at(v, "msg=VR1_SETTLE_PAIR_SECOND ");
        v[i] = v[i].replace("spawned=1", "spawned=0");
    });
    fails(&unspawned, "SETTLE_EXIT", "an unspawned settle thread");
    // The same boot graded as an ordinary benchmark image: the extra exit is owed by no one, and
    // the existing exit obligation fails it.
    let (n, out) = census_of(FIX_SETTLE, PERF);
    assert!(
        n > 0 && out.contains("FORK/EXIT"),
        "the settle exit passed on an ordinary image:\n{out}"
    );
    // And the ordinary benchmark boot graded as a settle image owes a settle thread it never had.
    let (n, out) = census_of(FIX_PERF, SETTLE);
    assert!(n > 0 && out.contains("SETTLE_EXIT"), "{out}");
}

// ── VFS-RING1 recovery: the settle witness's refusal control ────────────────────────────────
//
// The refusal control (`nc-nr6-waiter-refuse`) answers the disputed interleaving with the
// pre-repair WouldBlock, and the refusal reaches the clients, so init's seal fails by design.
// qual-4's strict RISC-V refuse boot failed CORE only on the `perf` obligations' WITNESS rule. The
// fixture is an extract of that archived boot (provenance in its header). On the control, a
// failed seal is accepted only together with the injected refusal of the settle thread's own call.

const REFUSE: &str = "vfs-perf-witness+refuse";
const FIX_REFUSE: &str =
    include_str!("../scripts/fixtures/riscv-workload/vfs-perf-refuse-control.txt");

fn refusal_lines(v: &[String], tid: &str) -> Vec<usize> {
    v.iter()
        .enumerate()
        .filter(|(_, l)| {
            (l.starts_with("IPCCALL_QUEUED_SPLIT_ORDERING ")
                || l.starts_with("IPCCALL_QUEUED_SPLIT_REFUSED reason=waiter_ordering "))
                && l.contains(&format!(" tid={tid} "))
        })
        .map(|(i, _)| i)
        .collect()
}

#[test]
fn ring_refuse_the_control_image_reconciles_its_injected_refusal() {
    let (n, out) = smoke_of(FIX_REFUSE, REFUSE);
    assert_eq!(n, 0, "{out}");
    let t = settle_thread(FIX_REFUSE);
    for want in [
        format!("settle_thread={t}"),
        "settle_witness=1".to_owned(),
        "refused=3".to_owned(),
        "refused_disputed=1".to_owned(),
        "RISCV_WORKLOAD_OBLIGATIONS workload=vfs-perf-witness result=ok".to_owned(),
    ] {
        assert!(out.contains(&want), "{want}:\n{out}");
    }
    assert!(
        FIX_REFUSE.contains("msg=VP1_SEAL result=fail fails=3 "),
        "the fixture's own seal failed"
    );
}

#[test]
fn ring_refuse_each_wrong_control_fails() {
    let t = settle_thread(FIX_REFUSE);
    let fails = |log: &str, rule: &str, why: &str| {
        let (n, out) = census_of(log, REFUSE);
        assert!(n > 0, "{why} passed:\n{out}");
        assert!(out.contains(rule), "{why} did not fail {rule}:\n{out}");
    };
    // The failed seal without any injected refusal: a missed interleaving.
    let none = edit(FIX_REFUSE, |v| {
        v.retain(|l| {
            !l.starts_with("IPCCALL_QUEUED_SPLIT_ORDERING ")
                && !l.starts_with("IPCCALL_QUEUED_SPLIT_REFUSED reason=waiter_ordering ")
        })
    });
    fails(
        &none,
        "REFUSE: no injected waiter_ordering refusal",
        "a failed seal without the injected refusal",
    );
    // Only the clients' refusals: the settle thread's own call was never refused.
    let others = edit(FIX_REFUSE, |v| {
        for i in refusal_lines(v, &t).into_iter().rev() {
            v.remove(i);
        }
    });
    fails(
        &others,
        "the disputed interleaving was not exercised",
        "only other callers refused",
    );
    // The settle thread refused at another state than the disputed one.
    let state = edit(FIX_REFUSE, |v| {
        let i = refusal_lines(v, &t)[0];
        v[i] = v[i].replace("found=receiver_not_claimable", "found=receiver_blocked");
    });
    fails(
        &state,
        "the disputed interleaving was not exercised",
        "a refusal at another state",
    );
    // A refusal record without its ordering record, and an ordering record without its refusal.
    let orphan = edit(FIX_REFUSE, |v| {
        let i = refusal_lines(v, &t)[0];
        v.remove(i);
    });
    fails(&orphan, "REFUSE:", "a refusal without its ordering record");
    let unrefused = edit(FIX_REFUSE, |v| {
        let i = refusal_lines(v, &t)[1];
        v.remove(i);
    });
    fails(
        &unrefused,
        "REFUSE:",
        "an ordering record without its refusal",
    );
    // The seal: inconsistent accounting, malformed, by another task, or twice.
    let seal = |a: &'static str, b: &'static str| {
        edit(FIX_REFUSE, move |v| {
            let i = at(v, "msg=VP1_SEAL result=fail fails=3 ");
            v[i] = v[i].replacen(a, b, 1);
        })
    };
    fails(
        &seal("fails=3", "fails=0"),
        "failure accounting is inconsistent",
        "result=fail with fails=0",
    );
    fails(
        &seal("result=fail", "result=ok"),
        "failure accounting is inconsistent",
        "result=ok with fails=3",
    );
    fails(
        &seal(" b_tid=", " btid="),
        "is malformed",
        "a malformed seal",
    );
    fails(
        &seal("USER_LOG tid=1 ", "USER_LOG tid=10012 "),
        "WITNESS: VP1_SEAL",
        "a seal by a client",
    );
    let twice = edit(FIX_REFUSE, |v| {
        let i = at(v, "msg=VP1_SEAL result=fail fails=3 ");
        let line = v[i].clone();
        v.insert(i, line);
    });
    fails(&twice, "WITNESS: VP1_SEAL", "two seals");
    // The settle thread's exit is still owed on the control.
    let no_exit = edit(FIX_REFUSE, |v| {
        let i = v
            .iter()
            .position(|l| {
                l.starts_with("YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=16 ")
                    && l.contains(&format!(" outgoing={t} "))
            })
            .expect("the settle thread's NR 16");
        v.remove(i);
    });
    fails(
        &no_exit,
        "SETTLE_EXIT",
        "the control without its settle exit",
    );
}

#[test]
fn ring_refuse_only_the_control_image_may_refuse_or_fail_its_seal() {
    // The same boot on the ordinary settle witness image: its seal fails, and no other image
    // refuses a call that way.
    let (n, out) = census_of(FIX_REFUSE, SETTLE);
    assert!(n > 0, "{out}");
    assert!(
        out.contains("is not init's result=ok") && out.contains("REFUSE:"),
        "{out}"
    );
    // On the plain benchmark image the settle exit is owed by no one as well.
    let (n, out) = census_of(FIX_REFUSE, PERF);
    assert!(
        n > 0 && out.contains("REFUSE:") && out.contains("FORK/EXIT"),
        "{out}"
    );
    // The settle witness's own boot, graded as the control: it never refused a call.
    let (n, out) = census_of(FIX_SETTLE, REFUSE);
    assert!(
        n > 0 && out.contains("REFUSE: no injected waiter_ordering refusal"),
        "{out}"
    );
}

// ── VFS-SESSION1: the witnesses' exited clients and VFS's parked full-queue sends ────────────

// RISCV-CENSUS2: the fixture carries VFS's dispatcher (10002) and ramfs A's endpoint 21. The parking
// thread is a lane proven on VFS's own path (created by the dispatcher, started as lane 0), and each
// exited client's exit carries the kernel's own exit records, as every archived boot does.
fn exit_records(t: u32) -> Vec<String> {
    vec![
        format!("EXIT_TASK_CLAIM_RETIRED tid={t} asid=14 pid={t} code=0 token=1 caller_records=0"),
        format!("EXIT_TASK_SYSCALL_DISPATCHED nr=16 tid={t} asid=14 target=self result=ok"),
        format!("EXIT_TASK_LIFECYCLE_TRANSITION tid={t} asid=14 syscall_returns=0 result=ok"),
        format!(
            "QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit_current_task_switch_required tid={t} cpu=0"
        ),
    ]
}

fn vs1_shape(v: &mut Vec<String>) {
    v.push(
        "SPAWN_THREAD_SPLIT_OK parent_tid=10002 tid=10020 entry=0x1 stack=0x2 tls=0x3 result=ok"
            .to_owned(),
    );
    v.push(
        "USER_LOG tid=10002 msg=VFS_LANE_START lane=0 tid=10020 reply_ep=7 instance=0".to_owned(),
    );
    for rep in 0..3 {
        v.push(format!(
            "USER_LOG tid=1 msg=VS1_FULL_D rep={rep} part=1 flood_accepted=8 full=1 vfs_in_send=1"
        ));
        v.push(format!(
            "IPCCALL_PARK_SPLIT_PUBLISHED tid=10020 endpoint=21 endpoint_generation=1 reply_cap=9 \
             record_generation={rep} result=blocking_publication_pending"
        ));
        v.push(format!(
            "{D} nr=6 cpu=0 result=post_work_committed finalized=0"
        ));
    }
    for t in [10030, 10031, 10032] {
        v.push(format!("SPAWN_FROM_MO_OK image_id=11 spawned_tid={t}"));
        v.push(format!("{D} nr=29 cpu=0 result=ok"));
        v.extend(exit_records(t));
        v.push(format!(
            "{D} nr=16 cpu=0 result=queue_advance_committed outgoing={t} captured=0 committed=0 a0=0"
        ));
    }
    v.push(
        "USER_LOG tid=1 msg=VS1_ABANDON round=exit mode=exit x_tid=10030 y_tid=10031 x_sent=1 y_sent=1"
            .to_owned(),
    );
    v.push("USER_LOG tid=1 msg=VS1_D_EXIT x_tid=10032 open=0 reg=0 exit=0".to_owned());
}

#[test]
fn vs1_the_benchmark_image_owes_its_exited_clients_and_parked_sends() {
    let vs1 = edit(FIX_PERF, vs1_shape);
    let (n, out) = smoke_of(&vs1, PERF);
    assert_eq!(n, 0, "{out}");
    assert!(
        out.contains("RISCV-STRICT1: workload=vfs-perf-witness nr29_owed=12 nr12=0 nr16=3 nr6=6"),
        "{out}"
    );
    // An exit nobody named, a park by a thread that is not VFS's, and a named client that never
    // exited each fail, even where a total still adds up.
    let stray_exit = edit(&vs1, |v| {
        let i = at(v, "outgoing=10032");
        v[i] = v[i].replace("outgoing=10032", "outgoing=10009");
    });
    assert!(census_of(&stray_exit, PERF).0 > 0);
    let foreign_park = edit(&vs1, |v| {
        let i = at(v, "IPCCALL_PARK_SPLIT_PUBLISHED tid=10020");
        v[i] = v[i].replace("tid=10020", "tid=10012");
    });
    assert!(census_of(&foreign_park, PERF).0 > 0);
    let no_exit = edit(&vs1, |v| {
        let i = at(v, "outgoing=10031");
        v.remove(i);
    });
    assert!(census_of(&no_exit, PERF).0 > 0);
    // Without the witness's own lines the extra spawns and exits are owed by no one.
    let unnamed = edit(&vs1, |v| {
        let i = at(v, "msg=VS1_D_EXIT ");
        v.remove(i);
    });
    assert!(census_of(&unnamed, PERF).0 > 0);
    // RISCV-CENSUS2: an exit without its kernel exit records, a park by a thread that only CLAIMS
    // to be a lane (no creation by the dispatcher), and a park on an endpoint no backend receives
    // on each fail, at the same totals.
    let bare_exit = edit(&vs1, |v| {
        let i = at(v, "EXIT_TASK_CLAIM_RETIRED tid=10031 ");
        v.remove(i);
    });
    let (n, out) = census_of(&bare_exit, PERF);
    assert!(
        n > 0 && out.contains("FORK/EXIT: tid 10031: exit claim"),
        "{out}"
    );
    let claimed_lane = edit(&vs1, |v| {
        let i = at(v, "SPAWN_THREAD_SPLIT_OK parent_tid=10002 tid=10020 ");
        v.remove(i);
    });
    let (n, out) = census_of(&claimed_lane, PERF);
    assert!(
        n > 0 && out.contains("the parked sender is not one of"),
        "{out}"
    );
    let unowned = edit(&vs1, |v| {
        for l in v
            .iter_mut()
            .filter(|l| l.starts_with("IPCCALL_PARK_SPLIT_PUBLISHED tid=10020 "))
        {
            *l = l.replace("endpoint=21 ", "endpoint=99 ");
        }
    });
    let (n, out) = census_of(&unowned, PERF);
    assert!(
        n > 0 && out.contains("endpoint 99 is received on by []"),
        "{out}"
    );
}

// ------------------------------------------------------------------------------------------------
// VFS-RING1 recovery — the fd workload's NR 6 deliveries to VFS.
//
// VFS-RING1's two strict RISC-V fd boots (qual-1r1 W_fd, qual-1f F1) each failed only this census:
// one NR 6 split delivery to VFS (by the fork child, then by the witness thread) that the `fd`
// obligations did not count. SESSION1's qual-3 fd boot carries two (by init). These fixtures are
// extracts of those three archived boots; provenance in each header.

const FIX_FD_DELIVER_CHILD: &str =
    include_str!("../scripts/fixtures/riscv-workload/fd-witness-deliver-child.txt");
const FIX_FD_DELIVER_THREAD: &str =
    include_str!("../scripts/fixtures/riscv-workload/fd-witness-deliver-thread.txt");
const FIX_FD_DELIVER_INIT: &str =
    include_str!("../scripts/fixtures/riscv-workload/fd-witness-deliver-init.txt");
const FD: &str = "vfs-fd-witness";
const DELIVER_CHILD: &str = "IPCCALL_DELIVER_SPLIT_OK tid=10011 endpoint=10 waiter_tid=10002";
const NR6_CHILD: &str =
    "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=6 cpu=1 result=post_work_committed finalized=1";

#[test]
fn vr1r_the_archived_fd_deliveries_are_each_reconciled() {
    for (log, who) in [
        (FIX_FD_DELIVER_CHILD, "fork child"),
        (FIX_FD_DELIVER_THREAD, "witness thread"),
    ] {
        let (n, out) = census_of(log, FD);
        assert_eq!(n, 0, "the {who}'s delivery:\n{out}");
        assert!(out.contains("nr6=1"), "{who}:\n{out}");
    }
    // SESSION1's boot: both of init's deliveries reconcile; its own fd seal failure is the only
    // failure left, and it is the witness's, not the census's.
    let (n, out) = census_of(FIX_FD_DELIVER_INIT, FD);
    assert_eq!(n, 1, "{out}");
    assert!(out.contains("WITNESS: the seal"), "{out}");
    assert!(out.contains("nr6=2"), "{out}");
    assert!(
        !out.contains("DELIVER:") && !out.contains("outside the retired set"),
        "{out}"
    );
}

#[test]
fn vr1r_a_delivery_by_another_caller_endpoint_or_receiver_fails() {
    let cases: [(&str, &str, &str); 4] = [
        (
            "a caller outside the fd workload (ramfs A)",
            "tid=10011 ",
            "tid=10006 ",
        ),
        (
            "an endpoint VFS's dispatcher does not receive on",
            "endpoint=10 ",
            "endpoint=21 ",
        ),
        (
            "a receiver other than VFS's dispatcher",
            "waiter_tid=10002",
            "waiter_tid=10007",
        ),
        (
            "a delivery that did not succeed",
            "len=43 result=ok",
            "len=43 result=fail",
        ),
    ];
    for (why, a, b) in cases {
        let log = edit(FIX_FD_DELIVER_CHILD, |v| {
            let i = at(v, DELIVER_CHILD);
            v[i] = v[i].replacen(a, b, 1);
        });
        let (n, out) = census_of(&log, FD);
        assert!(n >= 1, "{why} accepted:\n{out}");
        assert!(
            out.contains("DELIVER:") && out.contains("fd-witness workload is not reconciled"),
            "{why}:\n{out}"
        );
    }
}

#[test]
fn vr1r_a_duplicate_or_unfinalized_match_fails() {
    // Two NR 6 dispatches for one delivery: the total is right, the pairing is not.
    let twice = edit(FIX_FD_DELIVER_CHILD, |v| {
        let i = at(v, NR6_CHILD);
        let line = v[i].clone();
        v.insert(i + 1, line);
    });
    let (n, out) = census_of(&twice, FD);
    assert!(n >= 1 && out.contains("DELIVER:"), "{out}");
    // One dispatch matched by two delivery records of one record incarnation.
    let shared = edit(FIX_FD_DELIVER_CHILD, |v| {
        let i = at(v, DELIVER_CHILD);
        let line = v[i].clone();
        v.insert(i, line);
    });
    let (n, out) = census_of(&shared, FD);
    assert!(n >= 1 && out.contains("DELIVER:"), "{out}");
    // A dispatch that did not finalize.
    let unfinalized = edit(FIX_FD_DELIVER_CHILD, |v| {
        let i = at(v, NR6_CHILD);
        v[i] = v[i].replace("finalized=1", "finalized=0");
    });
    let (n, out) = census_of(&unfinalized, FD);
    assert!(n >= 1 && out.contains("DELIVER:"), "{out}");
    // The reply-cap execution never ran for this record, or did not finish ok.
    let no_seam = edit(FIX_FD_DELIVER_CHILD, |v| {
        let i = at(
            v,
            "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10002 reply_index=1 reply_gen=151",
        );
        v.remove(i);
    });
    let (n, out) = census_of(&no_seam, FD);
    assert!(n >= 1 && out.contains("DELIVER:"), "{out}");
    let failed = edit(FIX_FD_DELIVER_CHILD, |v| {
        let i = at(
            v,
            "DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok",
        );
        v[i] = "DISPATCH_POST_WORK_FAIL kind=blocked_waiter_reply_cap reason=user_copy".to_owned();
    });
    let (n, out) = census_of(&failed, FD);
    assert!(n >= 1 && out.contains("DELIVER:"), "{out}");
}

#[test]
fn vr1r_an_unrelated_syscall_at_the_same_total_fails() {
    // The delivery's NR 6 line replaced by an NR 7 of the same disposition: same total.
    let sub = edit(FIX_FD_DELIVER_CHILD, |v| {
        let i = at(v, NR6_CHILD);
        v[i] = v[i].replace(" nr=6 ", " nr=7 ");
    });
    let (n, out) = census_of(&sub, FD);
    assert!(n >= 2, "{out}");
    assert!(
        out.contains("outside the retired set") && out.contains("DELIVER:"),
        "{out}"
    );
}

// VFS-RING1 recovery (twentieth commit) — a VFS lane's delivery to a RAMFS backend. qual-4's
// strict RISC-V fd boot failed only this census: VFS's lane 0 (created and started by VFS's
// dispatcher) forwarded to ramfs B, blocked in its receive on the other CPU, through the split
// deliver route. The fixture is an extract of that archived boot (provenance in its header).

const FIX_FD_DELIVER_LANE: &str =
    include_str!("../scripts/fixtures/riscv-workload/fd-witness-deliver-lane.txt");
const DELIVER_LANE: &str = "IPCCALL_DELIVER_SPLIT_OK tid=10007 endpoint=24 waiter_tid=10009";
const SEAM_LANE: &str = "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10009 reply_index=2 reply_gen=154";

#[test]
fn vr1r_a_vfs_lane_delivery_to_its_ramfs_backend_reconciles() {
    let (n, out) = smoke_of(FIX_FD_DELIVER_LANE, FD);
    assert_eq!(n, 0, "{out}");
    assert!(
        out.contains("nr6=1") && out.contains("ramfs_b=10009"),
        "{out}"
    );
}

#[test]
fn vr1r_each_wrong_lane_delivery_fails() {
    let fails = |log: &str, why: &str| {
        let (n, out) = census_of(log, FD);
        assert!(n >= 1, "{why} accepted:\n{out}");
        assert!(
            out.contains("DELIVER:") && out.contains("fd-witness workload is not reconciled"),
            "{why}:\n{out}"
        );
    };
    let sub = |pat: &'static str, a: &'static str, b: &'static str| {
        edit(FIX_FD_DELIVER_LANE, move |v| {
            let i = at(v, pat);
            v[i] = v[i].replacen(a, b, 1);
        })
    };
    let drop = |pat: &'static str| {
        edit(FIX_FD_DELIVER_LANE, move |v| {
            let i = at(v, pat);
            v.remove(i);
        })
    };
    // Cross-backend substitution: ramfs B reached on ramfs A's endpoint, and ramfs A on ramfs B's.
    fails(
        &sub(DELIVER_LANE, "endpoint=24 ", "endpoint=21 "),
        "ramfs B on ramfs A's endpoint",
    );
    let a_on_b = edit(FIX_FD_DELIVER_LANE, |v| {
        let i = at(v, DELIVER_LANE);
        v[i] = v[i].replace("waiter_tid=10009", "waiter_tid=10006");
        let j = at(v, SEAM_LANE);
        v[j] = v[j].replace("waiter_tid=10009", "waiter_tid=10006");
    });
    fails(&a_on_b, "ramfs A on ramfs B's endpoint");
    // The lane to VFS's own dispatcher, or to a server that is not a RAMFS backend.
    fails(
        &sub(
            DELIVER_LANE,
            "endpoint=24 waiter_tid=10009",
            "endpoint=10 waiter_tid=10002",
        ),
        "a lane delivering to VFS's dispatcher",
    );
    fails(
        &sub(DELIVER_LANE, "waiter_tid=10009", "waiter_tid=10004"),
        "a lane delivering to a server that is not a RAMFS backend",
    );
    // Lane identity needs both of the dispatcher's records.
    fails(
        &drop("SPAWN_THREAD_SPLIT_OK parent_tid=10002 tid=10007 "),
        "a lane without its thread creation",
    );
    fails(
        &drop("msg=VFS_LANE_START lane=0 tid=10007 "),
        "a lane without its VFS_LANE_START",
    );
    fails(
        &sub(
            "SPAWN_THREAD_SPLIT_OK parent_tid=10002 tid=10007 ",
            "parent_tid=10002",
            "parent_tid=1",
        ),
        "a lane created by another task",
    );
    fails(
        &sub(
            "msg=VFS_LANE_START lane=0 tid=10007 ",
            "USER_LOG tid=10002 ",
            "USER_LOG tid=10007 ",
        ),
        "a lane start logged by another task",
    );
    // A workload client delivering straight to ramfs B.
    fails(
        &sub(DELIVER_LANE, "tid=10007 ", "tid=10011 "),
        "a client delivering to ramfs B",
    );
    // A duplicate delivery: the record and its dispatch twice.
    let dup = edit(FIX_FD_DELIVER_LANE, |v| {
        let i = at(v, DELIVER_LANE);
        let pair = [v[i].clone(), v[i + 1].clone()];
        v.splice(i + 2..i + 2, pair);
    });
    fails(&dup, "a duplicate delivery");
    // Its dispatch not finalized; its reply never executed, or executed twice.
    fails(
        &sub(
            "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=6 ",
            "finalized=1",
            "finalized=0",
        ),
        "an unfinalized dispatch",
    );
    fails(&drop(SEAM_LANE), "no reply-cap execution");
    let twice = edit(FIX_FD_DELIVER_LANE, |v| {
        let j = at(v, SEAM_LANE);
        let line = v[j].clone();
        v.insert(j, line);
    });
    fails(&twice, "a reply executed twice");
}

// VFS-RING1 recovery (twenty-first commit) — a lane lane 0 started. Lane 0 starts lane N >= 1
// while it commits a mount (`start_lane_for`): in the same archived boot lane 0 (10007) created
// lane 1 (10008), logged `VFS_MOUNT_LANE prefix=/ram instance=3 lane=1` and its VFS_LANE_START.
// The fixture's delivery, moved onto lane 1 and ramfs A's own endpoint, must reconcile only with
// all three of lane 0's records.

fn lane1_delivery() -> String {
    edit(FIX_FD_DELIVER_LANE, |v| {
        let i = at(v, DELIVER_LANE);
        v[i] = v[i].replace(
            "tid=10007 endpoint=24 waiter_tid=10009",
            "tid=10008 endpoint=21 waiter_tid=10006",
        );
        let j = at(v, SEAM_LANE);
        v[j] = v[j].replace("waiter_tid=10009", "waiter_tid=10006");
    })
}

#[test]
fn vr1r_a_lane_started_by_lane_zero_reconciles_only_on_its_production_path() {
    let l1 = lane1_delivery();
    let (n, out) = smoke_of(&l1, FD);
    assert_eq!(n, 0, "{out}");
    assert!(out.contains("nr6=1"), "{out}");
    let fails = |log: &str, why: &str| {
        let (n, out) = census_of(log, FD);
        assert!(n >= 1 && out.contains("DELIVER:"), "{why} accepted:\n{out}");
    };
    let mutate = |pat: &'static str, a: &'static str, b: &'static str| {
        edit(&l1, move |v| {
            let i = at(v, pat);
            v[i] = v[i].replacen(a, b, 1);
        })
    };
    fails(
        &edit(&l1, |v| {
            let i = at(v, "msg=VFS_MOUNT_LANE prefix=/ram instance=3 lane=1");
            v.remove(i);
        }),
        "lane 1 without lane 0's mount commit record",
    );
    fails(
        &mutate(
            "SPAWN_THREAD_SPLIT_OK parent_tid=10007 tid=10008 ",
            "parent_tid=10007",
            "parent_tid=10002",
        ),
        "lane 1 created by the dispatcher",
    );
    fails(
        &mutate(
            "msg=VFS_LANE_START lane=1 tid=10008 ",
            "USER_LOG tid=10007 ",
            "USER_LOG tid=10002 ",
        ),
        "lane 1 started by the dispatcher",
    );
    fails(
        &mutate("msg=VFS_LANE_START lane=1 tid=10008 ", "lane=1 ", "lane=0 "),
        "a second lane 0, started by lane 0",
    );
    fails(
        &mutate(DELIVER_LANE_1, "endpoint=21 ", "endpoint=24 "),
        "lane 1 reaching ramfs A on ramfs B's endpoint",
    );
}

const DELIVER_LANE_1: &str = "IPCCALL_DELIVER_SPLIT_OK tid=10008 endpoint=21 waiter_tid=10006";

#[test]
fn vr1r_the_census_stays_strict_for_every_other_image() {
    // The same delivery, carried into images whose workload owes no NR 6, is outside the set.
    let pair = format!(
        "{}\n{NR6_CHILD}\n",
        FIX_FD_DELIVER_CHILD
            .lines()
            .find(|l| l.starts_with(DELIVER_CHILD))
            .expect("delivery")
    );
    for (log, w) in [
        (FIX_CORE, "core"),
        (FIX_MOUNT, "vfs-mount-witness"),
        (FIX_LIFE, "vfs-lifetime-witness"),
    ] {
        let (n, out) = census_of(&(log.to_owned() + &pair), w);
        assert!(n >= 1, "{w}:\n{out}");
        assert!(out.contains("outside the retired set"), "{w}:\n{out}");
    }
    // And the fd image without deliveries still owes none: the original fixture is unchanged.
    let (n, out) = census_of(FIX_FD, FD);
    assert_eq!(n, 0, "{out}");
    assert!(out.contains("nr6=0"), "{out}");
}
