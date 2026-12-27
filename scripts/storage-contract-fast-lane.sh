#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

# Storage wire contracts: virtio-blk and ext4 request/response vectors, FAT BPB parsing.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/verified-tests.sh"

verified_cases yarm-driver-servers lib \
  drivers::virtio_blk::backend::virtio::device::tests::request_golden_vector_stable \
  drivers::virtio_blk::backend::virtio::device::tests::response_golden_vector_stable

verified_cases yarm-fs-servers lib \
  fs::ext4::fs::framing_tests::ext4_request_frame_golden_vector_matches_contract \
  fs::ext4::fs::framing_tests::ext4_response_frame_golden_vector_matches_contract \
  fs::fat::fs::tests::bpb_parsing_reads_core_fields \
  fs::fat::fs::tests::fat12_bpb_parse_succeeds \
  fs::fat::fs::tests::fat16_bpb_parse_succeeds \
  fs::fat::fs::tests::fat32_bpb_parse_succeeds \
  fs::fat::fs::tests::invalid_bpb_rejected

echo "[ok] storage contract fast lane passed"
