        /// BASELINE PROBE (not committed): record counts at every point, without stopping.
        #[test]
        fn rollback1_zz_probe_counts() {
            use core::sync::atomic::Ordering;
            for branch in ["A", "B", "C"] {
                let fx = fixture();
                let _d = Drainer::arm();
                server_blocks_in(&fx, SRV_A);
                if branch == "C" {
                    fx.k.with(|s| s.bring_up_cpu(CpuId(1))).expect("cpu1");
                    fx.k.with(|s| s.rehome_unplaced_task_for_test(SERVER, CpuId(1))).unwrap();
                }
                let before = records(&fx);
                let (ack_a, seq_a) = nr6_claims_ack(&fx);
                let (k, server) = (&fx.k as *const SharedKernel, fx.server);
                if branch == "A" {
                    let _ = capture_attempt_record(&fx, &before, move || {
                        let k = unsafe { &*k };
                        assert!(k.register_server_reply_link_split(server.tid.0, server.asid, MAX_REPLY_CAPS - 1, 0x7777));
                    });
                }
                if branch == "B" { pin_server_offline(&fx); }
                if branch == "C" { crate::runtime::FORCE_POST_COPY_MEMBERSHIP.store(2, Ordering::Relaxed); }
                let out = nr6_drain(&fx, ack_a, seq_a, X_REQ);
                crate::runtime::FORCE_POST_COPY_MEMBERSHIP.store(0, Ordering::Relaxed);
                let after = records(&fx);
                std::println!("PROBE {branch} before={} outcome={out:?}", before.len());
                std::println!("PROBE {branch} after_failure={} {after:?}", after.len());
                if branch == "A" {
                    let _ = fx.k.unregister_server_reply_link_split(server.tid.0, server.asid, MAX_REPLY_CAPS - 1, 0x7777);
                }
                if branch == "B" { pin_server_home(&fx); }
                if branch == "C" { std::println!("PROBE C server_status={:?}", status(&fx, SERVER)); continue; }
                let (ack, seq) = nr6_claims_ack(&fx);
                let ok = nr6_drain(&fx, ack, seq, X_REQ).expect("retry");
                std::println!("PROBE {branch} after_retry={} retry_record={}/{} {:?}", records(&fx).len(), ok.record_index, ok.record_generation, records(&fx));
                let (_b, cap, _s) = delivered(&fx, fx.server.asid, SRV_A);
                let r = server_replies(&fx, cap, SRV_A, 5);
                std::println!("PROBE {branch} reply={r:?} after_reply={} {:?}", records(&fx).len(), records(&fx));
                let mut free = 0;
                let mut held = std::vec::Vec::new();
                while let Ok(r) = fx.k.reserve_reply_record_split(ThreadId(CALLER), fx.caller.asid, fx.reply_endpoint, None, None) { held.push(r); free += 1; }
                for (a, b) in held { fx.k.free_reserved_reply_record_split(a, b); }
                std::println!("PROBE {branch} allocatable={free} of {MAX_REPLY_CAPS}");
            }
        }

