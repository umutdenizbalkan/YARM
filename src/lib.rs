// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

#![no_std]

extern crate alloc;
extern crate self as yarm;

#[cfg(all(feature = "hosted-dev", target_os = "none"))]
compile_error!(
    "feature `hosted-dev` cannot be enabled for bare-metal targets (target_os=\"none\"); build with --no-default-features for x86_64-yarm-none"
);

#[cfg(all(feature = "hosted-dev", not(target_os = "none")))]
pub extern crate std;

pub mod arch;
pub mod kernel;
pub mod runtime;

/// The kernel's diagnostic line. With the `console-quiet` benchmark feature
/// ([`kernel::printk::CONSOLE_QUIET`]) the print is a dead branch: the arguments are not
/// evaluated, nothing is formatted or written, and the suppression is counted
/// ([`kernel::printk::quiet_suppressed`]). Arguments must therefore have no effect the kernel
/// relies on (`tests/vs1_console_quiet_scope.rs` checks every call site).
#[macro_export]
macro_rules! yarm_log {
    ($($arg:tt)*) => {{
        #[cfg(all(feature = "hosted-dev", not(target_os = "none")))]
        {
            $crate::std::println!($($arg)*);
        }
        #[cfg(not(all(feature = "hosted-dev", not(target_os = "none"))))]
        {
            if $crate::kernel::printk::CONSOLE_QUIET {
                $crate::kernel::printk::note_quiet_suppressed();
            } else {
                $crate::pr_info!($($arg)*);
                let _ = $crate::kernel::printk::printk_flush();
            }
        }
    }};
}

/// A line printed in every console mode: user NR 15 lines and the quiet mode's own accounting
/// (`KCONSOLE_MODE`, `KCONSOLE_QUIET`). Identical to [`yarm_log!`] without `console-quiet`.
#[macro_export]
macro_rules! yarm_log_always {
    ($($arg:tt)*) => {{
        #[cfg(all(feature = "hosted-dev", not(target_os = "none")))]
        {
            $crate::std::println!($($arg)*);
        }
        #[cfg(not(all(feature = "hosted-dev", not(target_os = "none"))))]
        {
            $crate::pr_info!($($arg)*);
            let _ = $crate::kernel::printk::printk_flush();
        }
    }};
}
