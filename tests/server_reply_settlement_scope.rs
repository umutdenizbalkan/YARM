// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-RING1 recovery — every userspace reply is settled, and no reply result is discarded.
//!
//! qual-1's W_1b RISC-V boot hung because ext4_srv made one NR 7 attempt, met the kernel's
//! non-mutating `WouldBlock` (its caller was still blocking on the other hart) and discarded it:
//! the reply was lost and the caller waited forever. Twelve other servers had the same shape, and
//! servers on the settled helper discarded its result too.
//!
//! The guard, over every `.rs` file under `crates/*/src` outside `#[cfg(test)] mod tests` blocks:
//! * no call of `syscall::ipc_reply(`, `syscall::ipc_reply_settled(` or `syscall::settle_reply(`
//!   discards its result —
//!   `let _ = …;`, `let _name = …;`, a bare `…;` statement, or `….ok();` / `.is_ok();` /
//!   `.is_err();` as a whole statement;
//! * the single-attempt `syscall::ipc_reply(` appears only where an exact count is audited here:
//!   the init oracles, which must make exactly the NR 7 attempts they count.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The single-attempt reply sites, audited: kernel-semantics oracles in init, each making
/// precisely the attempts it counts (a duplicate reply, a late reply, a racing reply).
const SINGLE_ATTEMPT_AUDITED: &[(&str, usize)] = &[(
    "crates/yarm-control-plane-servers/src/control_plane/init/service.rs",
    // Nine, and since VM-COPYOUT2A the full-endpoint witness's second use of each capability.
    10,
)];

const SINGLE: &str = "syscall::ipc_reply(";
const SETTLED: &str = "syscall::ipc_reply_settled(";
/// The policy under `ipc_reply_settled`, called directly where a test drives it (ext4_srv).
const POLICY: &str = "syscall::settle_reply(";

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The source with every `#[cfg(test)]`-gated `mod … { … }` block removed.
fn production(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(at) = rest.find("#[cfg(test)]") {
        let after = &rest[at + "#[cfg(test)]".len()..];
        let trimmed = after.trim_start();
        let is_mod = trimmed.starts_with("mod ") || trimmed.starts_with("pub mod ");
        let open = trimmed.find('{');
        let semi = trimmed.find(';');
        if !is_mod || open.is_none() || semi.is_some_and(|s| s < open.unwrap()) {
            out.push_str(&rest[..at + "#[cfg(test)]".len()]);
            rest = after;
            continue;
        }
        out.push_str(&rest[..at]);
        let body_start = after.len() - trimmed.len() + open.unwrap();
        let mut depth = 0usize;
        let mut end = after.len();
        for (i, c) in after[body_start..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = body_start + i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// `src` with every comment's characters replaced by spaces (newlines kept), so offsets and line
/// numbers are unchanged and a comment never reads as code — or hides it.
fn blank_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for c in &mut out[from..to] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                let end = src[i..].find('\n').map_or(b.len(), |n| i + n);
                blank(&mut out, i, end);
                i = end;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let mut depth = 0usize;
                let mut j = i;
                while j < b.len() {
                    if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                        depth += 1;
                        j += 2;
                    } else if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
                        depth -= 1;
                        j += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        j += 1;
                    }
                }
                blank(&mut out, i, j);
                i = j;
            }
            b'r' if matches!(b.get(i + 1), Some(b'"') | Some(b'#'))
                && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) =>
            {
                let hashes = b[i + 1..].iter().take_while(|&&c| c == b'#').count();
                if b.get(i + 1 + hashes) != Some(&b'"') {
                    i += 1;
                    continue;
                }
                let close = format!("\"{}", "#".repeat(hashes));
                let body = i + 2 + hashes;
                i = src[body..]
                    .find(&close)
                    .map_or(b.len(), |n| body + n + close.len());
            }
            b'"' => {
                let mut j = i + 1;
                while j < b.len() && b[j] != b'"' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                i = j + 1;
            }
            b'\'' if b.get(i + 2) == Some(&b'\'') => i += 3,
            b'\'' if b.get(i + 1) == Some(&b'\\') => {
                i = src[i + 2..].find('\'').map_or(b.len(), |n| i + 2 + n + 1);
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).expect("only ASCII bytes were blanked")
}

/// Each call of `needle` whose result is discarded, as the byte offset of the call.
fn discarded_calls(src: &str, needle: &str) -> Vec<usize> {
    let mut found = Vec::new();
    for (at, _) in src.match_indices(needle) {
        // What precedes the call within its statement: strip the path prefix and any `unsafe {`
        // openings, then everything up to the previous `;`, `{` or `}`.
        let mut before = src[..at].trim_end();
        before = before
            .strip_suffix("yarm_user_rt::")
            .unwrap_or(before)
            .trim_end();
        let mut unsafe_blocks = 0;
        loop {
            let t = before.trim_end();
            if let Some(s) = t.strip_suffix('{').map(str::trim_end) {
                if let Some(s) = s.strip_suffix("unsafe") {
                    before = s;
                    unsafe_blocks += 1;
                    continue;
                }
            }
            break;
        }
        let stmt_start = before.rfind([';', '{', '}']).map_or(0, |i| i + 1);
        let prefix: String = before[stmt_start..]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        // What follows the call: its closing parenthesis, the `unsafe` block closings.
        let open = at + needle.len() - 1;
        let mut depth = 0usize;
        let mut close = src.len();
        for (i, c) in src[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = open + i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let mut after = src[close..].trim_start();
        for _ in 0..unsafe_blocks {
            after = after.strip_prefix('}').unwrap_or(after).trim_start();
        }
        let after: String = after
            .chars()
            .filter(|c| !c.is_whitespace())
            .take(12)
            .collect();
        let underscore_binding = prefix.starts_with("let _")
            && prefix
                .trim_start_matches("let ")
                .split(['=', ':'])
                .next()
                .is_some_and(|name| name.trim().starts_with('_'));
        let bare_statement = prefix.is_empty()
            && (after.starts_with(';')
                || after.starts_with(".ok();")
                || after.starts_with(".is_ok();")
                || after.starts_with(".is_err();"));
        if underscore_binding || bare_statement {
            found.push(at);
        }
    }
    found
}

fn line_of(src: &str, at: usize) -> usize {
    src[..at].matches('\n').count() + 1
}

#[test]
fn no_reply_result_is_discarded_and_single_attempts_are_audited() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rs_files(&root.join("crates"), &mut files);
    files.sort();
    let mut discards = Vec::new();
    let mut single: BTreeMap<String, usize> = BTreeMap::new();
    let mut settled_sites = 0;
    for path in &files {
        let rel = path
            .strip_prefix(root)
            .expect("under the root")
            .to_string_lossy()
            .replace('\\', "/");
        if !rel.contains("/src/") {
            continue;
        }
        let src = blank_comments(&production(&std::fs::read_to_string(path).expect("read")));
        for needle in [SINGLE, SETTLED, POLICY] {
            for at in discarded_calls(&src, needle) {
                discards.push(format!("{rel}:{} ({needle}…)", line_of(&src, at)));
            }
        }
        let n = src.matches(SINGLE).count();
        if n > 0 {
            single.insert(rel.clone(), n);
        }
        settled_sites += src.matches(SETTLED).count();
    }
    let audited: BTreeMap<String, usize> = SINGLE_ATTEMPT_AUDITED
        .iter()
        .map(|(f, n)| ((*f).to_string(), *n))
        .collect();
    let mut problems = Vec::new();
    if !discards.is_empty() {
        problems.push(format!(
            "reply results discarded (a dropped WouldBlock loses the reply and the caller waits \
             forever; a permanent refusal is the server's to handle):\n{}",
            discards.join("\n")
        ));
    }
    if single != audited {
        let unaudited: Vec<String> = single
            .iter()
            .filter(|(f, n)| audited.get(*f) != Some(*n))
            .map(|(f, n)| format!("{f}: {n} (audited: {:?})", audited.get(f)))
            .chain(
                audited
                    .iter()
                    .filter(|(f, _)| !single.contains_key(*f))
                    .map(|(f, n)| format!("{f}: 0 (audited: {n})")),
            )
            .collect();
        problems.push(format!(
            "single-attempt `syscall::ipc_reply(` outside its audited count — a server replies \
             through `ipc_reply_settled` (or `settle_reply`), which retries the kernel's \
             WouldBlock:\n{}",
            unaudited.join("\n")
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
    assert!(
        settled_sites >= 25,
        "the settled sites were found ({settled_sites})"
    );
}

/// The detector itself: each discard form is caught, and each form that uses the result is not.
#[test]
fn the_discard_detector_catches_each_discard_form() {
    let discards = [
        "fn f() { let _ = unsafe { yarm_user_rt::syscall::ipc_reply_settled(c, &m) }; }",
        "fn f() { let _ = unsafe { yarm_user_rt::syscall::ipc_reply(c, &m) }; }",
        "fn f() { let _ignored = unsafe { yarm_user_rt::syscall::ipc_reply(c, &m) }; }",
        "fn f() { let _: Result<(), E> = unsafe { yarm_user_rt::syscall::ipc_reply(c, &m) }; }",
        "fn f() { unsafe { yarm_user_rt::syscall::ipc_reply_settled(c, &m) }; }",
        "fn f() { unsafe { yarm_user_rt::syscall::ipc_reply_settled(c, &m).ok(); } }",
        "fn f() { unsafe { yarm_user_rt::syscall::ipc_reply(c, &m) }.is_ok(); }",
        "fn f() { let _ =\n    unsafe { yarm_user_rt::syscall::ipc_reply_settled(\n c,\n &m,\n ) };\n}",
        "fn f() { yarm_user_rt::syscall::settle_reply(&mut k, c, &m, 4096); }",
    ];
    for src in discards {
        let n: usize = [SINGLE, SETTLED, POLICY]
            .iter()
            .map(|x| discarded_calls(src, x).len())
            .sum();
        assert_eq!(n, 1, "missed: {src}");
    }
    let uses = [
        "fn f() { if let Err(e) = unsafe { yarm_user_rt::syscall::ipc_reply_settled(c, &m) } { log(e); } }",
        "fn f() { let sent = unsafe { yarm_user_rt::syscall::ipc_reply_settled(c, &m) }; }",
        "fn f() { match unsafe { yarm_user_rt::syscall::ipc_reply_settled(c, &m) } { _ => {} } }",
        "fn f() { let ok = unsafe { yarm_user_rt::syscall::ipc_reply_settled(c, &m) }.is_ok(); }",
        "fn f() -> R { unsafe { yarm_user_rt::syscall::ipc_reply(c, &m) } }",
        "fn f() -> R { unsafe { yarm_user_rt::syscall::ipc_reply(c, &m) }?; Ok(()) }",
        "fn f() -> O { Some(yarm_user_rt::syscall::settle_reply(k, c, &m, 4096)) }",
    ];
    for src in uses {
        let n: usize = [SINGLE, SETTLED, POLICY]
            .iter()
            .map(|x| discarded_calls(src, x).len())
            .sum();
        assert_eq!(n, 0, "flagged a use: {src}");
    }
}

/// A comment directly above a discard does not hide it, and a call named only in a comment is not a
/// call.
#[test]
fn comments_neither_hide_a_discard_nor_count_as_calls() {
    let src = blank_comments(
        "fn f() {\n    if ok {\n        // SAFETY: the reply capability {of} this request; ok.\n        let _ = unsafe { yarm_user_rt::syscall::ipc_reply(c, &m) };\n    }\n    /* syscall::ipc_reply( */ let s = \"// not a comment\";\n}\n",
    );
    assert_eq!(discarded_calls(&src, SINGLE).len(), 1);
    assert_eq!(src.matches(SINGLE).count(), 1);
    assert!(
        src.contains("\"// not a comment\""),
        "string contents are kept"
    );
    assert_eq!(line_of(&src, src.find(SINGLE).unwrap()), 4);
}

/// `#[cfg(test)] mod` blocks are left out; gated items that are not test modules are kept.
#[test]
fn test_modules_are_left_out_and_nothing_else() {
    let src = "a();\n#[cfg(test)]\nmod tests {\n fn t() { let _ = x(); { } }\n}\nb();\n#[cfg(test)]\nfn g() {}\n";
    let p = production(src);
    assert!(p.contains("a();") && p.contains("b();") && p.contains("fn g() {}"));
    assert!(!p.contains("fn t()"));
}
