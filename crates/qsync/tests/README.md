# qsync CLI integration tests

`e2e.rs` runs the real `qsync` binary over loopback with a fake `ssh` shim:

- normal transfer, destination cleanup and byte-for-byte comparison;
- `--port-range` binding inside the requested range;
- recovery from a complete `.part` left before the final rename;
- recovery from a renamed destination with a residual `.meta`.

Large-file, real-SSH and network experiments live in `experiments/`, not here.
