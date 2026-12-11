# Test data

Large files are generated locally and are not committed.

```bash
./scripts/gen-testdata.sh 1G testdata/test-1G.bin
./scripts/gen-testdata.sh 10G testdata/test-10G.bin
```

`gen-testdata.sh` writes zeros with `dd conv=fsync`. Zeros are fine for
throughput and raw I/O tests.

For resume and chunk-placement correctness, use non-zero data. An all-zero file
makes every 16 MiB chunk hash identical, so a per-chunk hash check cannot detect
wrong chunk placement:

```bash
dd if=/dev/urandom of=testdata/test-1G-random.bin bs=1m count=1024 conv=fsync
```

`experiments/configs/m3-resume.json` uses `test-1G-random.bin`. The experiment
runner records its SHA-256 in `meta.json`.
