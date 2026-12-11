# qsync CLI integration tests

Planned for M4:

- `local_transfer.rs` — run sender/receiver over loopback without SSH; compare
  destination BLAKE3 with source.
- `ssh_contract.rs` — requires a configured SSH host; `#[ignore]` by default.

Large-file and fault-injection experiments live in `experiments/`, not here.
