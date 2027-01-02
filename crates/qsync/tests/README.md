# qsync CLI integration tests

`e2e/` runs the real `qsync` binary over loopback with a fake `ssh` shim;
tests are grouped by area (`transfer.rs`, `ssh_send.rs`, `socks5.rs`,
`bandwidth.rs`, `persistent.rs`, `receive.rs`), with shared helpers in
`common.rs`:

- normal transfer, destination cleanup and byte-for-byte comparison;
- `--port-range` binding inside the requested range;
- recovery from a complete `.part` left before the final rename;
- recovery from a renamed destination with a residual `.meta`.

Large-file, real-SSH and network experiments live in `experiments/`, not here.
