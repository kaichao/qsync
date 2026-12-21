# qsync experiments

This directory is for reproducible, experiment-driven performance work. It is
not part of the release build.

> 这里是实验与复现文档，不是用户指南。用户安装和操作见
> [`docs/user-guide.md`](../docs/user-guide.md)，计划和边界见
> [`docs/roadmap.md`](../docs/roadmap.md)。

## Layout

```text
configs/   committed parameter files (JSON)
scripts/   runners and collectors
results/   raw results (gitignored, one directory per run)
reports/   committed summaries and conclusions
```

## Rules

1. Change one variable at a time; keep everything else fixed.
2. Record the exact commit, rustc/cargo versions, host, kernel, CPU, NIC, disk,
   file path/size, command line and config.
3. Run each data point at least 3 times; report median plus min/max.
4. Keep raw JSONL/CSV in `results/<experiment>-<timestamp>/`; keep the summary
   and conclusion in `reports/<experiment>.md`.
5. State the hypothesis before running; state whether it was supported after.
6. Do not edit code and experiment config in the same commit.
7. Large test files are generated into `testdata/`; never commit them.

## M1

Generate a file and run the connection sweep:

```bash
./scripts/gen-testdata.sh 1G testdata/test-1G.bin
docker build --target m1-runtime -t qsync-m1:dev .
python3 experiments/scripts/run_m1_sweep.py \
  experiments/configs/m1-connections.json --runner docker
```

The runner uses `cargo` when available, otherwise falls back to Docker. It can
be forced with `--runner cargo|docker`. The Docker path mounts the source file's
parent directory read-only at `/data` and runs the `m1-tcp` entrypoint.

The runner writes `meta.json`, `raw.jsonl` and `runs.csv` under
`experiments/results/`, and prints the result directory.

## M2

M2 compares the raw M1 TCP path against the framed/checksummed M2 path in the
same session:

```bash
docker build --target proto-runtime -t qsync-proto:dev .
python3 experiments/scripts/run_m2_compare.py \
  experiments/configs/m2-compare.json --skip-build
```

Both implementations run from `qsync-proto:dev` with the source mounted at
`/data:ro`. The script runs M1 and M2 interleaved so host load affects both
sides similarly. M2's `local` wall time includes post-transfer hash
verification; use the sender/receiver throughput fields, not `wall_ms`, for the
comparison.

The configs request one discarded warm-up pass (`warmup`). Use the tmpfs config
when measuring protocol/checksum overhead; it copies source and output into
RAM-backed mounts so disk writeback does not dominate:

```bash
python3 experiments/scripts/run_m2_compare.py \
  experiments/configs/m2-compare-tmpfs.json --skip-build
```

M2-only tuning of the in-flight window and local verification:

```bash
python3 experiments/scripts/run_m2_tune.py \
  experiments/configs/m2-tune-tmpfs.json --skip-build
```

The tuning runner records sender throughput and total process wall time. The
in-flight default stays 2; larger windows are prototype-only experiments
because they increase the uncommitted rework window.

## M3

M3 runs kill -9 at 10%, 50% and 90% progress, then resumes and verifies the
final file hash:

```bash
docker build --target m3-runtime -t qsync-m3:dev .
dd if=/dev/urandom of=testdata/test-1G-random.bin bs=1m count=1024 conv=fsync
python3 -I experiments/scripts/run_m3_resume.py \
  experiments/configs/m3-resume.json --skip-build
```

The random source is intentional: all-zero data gives identical chunk hashes,
so the chunk-hash check would not catch wrong chunk placement.

Each measured run uses a fresh tmpfs output. The runner records committed
chunks/bytes at the crash, resumed chunks, resent bytes, checkpoint count and
wall time in `meta.json`, `raw.jsonl`, `runs.csv` and `summary.json`. The
experiment checks correctness and recovery, not peak throughput. Results are in
`reports/m3-resume.md`.

## M4

M4 的验收以真实二进制为主，不再新增原型：

```bash
cargo test --workspace
```

`crates/qsync/tests/e2e.rs` 用本地 fake `ssh` 透传远端 `qsync server --stdio`，
然后走真实 TCP 数据面。手工崩溃/续传和错误码验证见
`reports/m4-ssh-integration.md`；真实 SSH 和容器网络实验见 M5。

## M5

M5 不再用 fake `ssh`，而是在 Docker 中运行真实 OpenSSH daemon：一个 server
容器跑 `sshd` 和 `qsync server`，一个 client 容器跑 `qsync send`，两者通过
user-defined bridge 网络通信。它验证真实 SSH 认证、控制通道和 TCP 数据面，
但仍是容器网络，不是物理网卡。

```bash
docker build --target m5-runtime -t qsync-m5:dev .
python3 -I experiments/scripts/run_m5_baseline.py \
  experiments/configs/m5-baseline.json --skip-build
```

烟测可加 `--only tmpfs-1g --repeats 1`。脚本自动生成非零随机源文件，采集
qsync 吞吐、wall time、client/server CPU 和 RSS、iperf3 网络基线、服务端
磁盘写入基线，并用 SHA-256 校验目标文件。原始结果写入
`experiments/results/m5-baseline-*`，结论见 `reports/m5-baseline.md`。

真实 SSH 下的 kill -9 续传检查：

```bash
python3 -I experiments/scripts/run_m5_resume.py \
  experiments/configs/m5-resume.json --skip-build
```

它在 4 GiB 源文件传输到 30% 进度后 `pkill -9` 远端 qsync server，再重跑同一
命令，校验 meta bitmap、续传字节数和最终 SHA-256。结果写入
`experiments/results/m5-resume-*`。

物理 10GE 基线使用 r01/r02（CentOS 7，10.255.11.1/2）。CentOS 7 的 glibc 2.17
无法直接运行 Debian 13 动态二进制，因此用 `x86_64-unknown-linux-musl` 静态
构建；构建和部署命令见 `reports/m5-physical.md`，原始结果在
`experiments/results/m5-physical-*`。

NAT/防火墙验证使用 client/router/server 三容器：router 做 DNAT 和
MASQUERADE，`FORWARD` 只放行 SSH 22 与数据端口段；正向传输校验 SHA-256，
反向用范围外端口确认防火墙会拦截：

```bash
python3 -I experiments/scripts/run_m5_nat.py \
  experiments/configs/m5-nat.json --skip-build
```

这是 Linux 容器 NAT，不是物理防火墙。结果写入
`experiments/results/m5-nat-*`，结论见 `reports/m5-nat.md`。

## M9 D1 multi-connection QUIC

`prototypes` 的 `m9` feature 包含 `m9-multi`；先用
`qsync-builder-musl:dev` 构建静态 musl 二进制并部署到 r01/r02 的
`/root/m9/m9-multi`，再运行：

```bash
python3 -I experiments/scripts/run_m9_multi.py \
  experiments/configs/m9-multi.json --cases D1-LAN-10ge --exact --repeat 3
```

WAN 用例会在 sender 的 `eno5` 上按 UDP base port 段加 netem；LAN 用例不加。
脚本记录两端 SHA-256、吞吐、进程/线程 CPU、RSS、RTT、cwnd 和每连接偏差。
原始结果在 `experiments/results/m9-multi/`，结论见 `reports/m9-multi.md`。

## M9 D2 multi-connection product path

D2 使用真实 `qsync` 二进制，构建静态 musl 并部署到 r01/r02 的
`/root/m9/qsync-d2`，再运行产品路径矩阵：

```bash
python3 -I experiments/scripts/run_m9_q4.py \
  experiments/configs/m9-d2.json --cases D2
```

`m9-d2.json` 按 case 指定 `quic_connections`、`quic_udp_buffer_mib`、
`inflight` 和 `chunk_mib`；runner 会把端口段扩到 N 个端口，并在 netem
中为每个 UDP 端口加过滤。原始结果在 `experiments/results/m9-q4/`，
结论见 `reports/m9-d2.md`。

## M9 D3 release validation

D3 使用 `qsync-d3` 静态 musl 二进制，覆盖 10GE LAN 双向、1 Gbps 老内核
WAN、`auto` 回归和故障续传。矩阵 runner 额外采集接收端进程/线程 CPU、
RSS 和 UDP 错误计数：

```bash
python3 -I experiments/scripts/run_m9_d3.py \
  experiments/configs/m9-d3.json --cases D3-LAN-FWD-1G,D3-LAN-REV-1G
```

kill/resume 矩阵单独运行：

```bash
python3 -I experiments/scripts/run_m9_d3_faults.py \
  experiments/configs/m9-d3.json
```

原始结果在 `experiments/results/m9-d3/`，结论见 `reports/m9-d3.md`。

## M9 W1-0 10G WAN baseline profiling

W1-0 用 v0.3.0 发布二进制在 10 Gbps netem、100 ms、0.1% 丢包、10 GiB
下采集产品基线、TCP+BBR 对照和 perf 分解。`m9-w1.json` 继承
`m9-d3.json` 的主机、接口和默认参数；runner 把命令和配置上传到控制端，
在远端建立后台队列，不在本地同步等待：

```bash
python3 -I experiments/scripts/run_m9_w1.py --dry-run
python3 -I experiments/scripts/run_m9_w1.py --launch
python3 -I experiments/scripts/run_m9_w1.py --status
python3 -I experiments/scripts/run_m9_w1.py \
  --fetch experiments/results/m9-w1/<run>
```

后台队列输出 `results.csv`、`results.jsonl`、采样器指标和 perf 文本报告；
原始结果在 `experiments/results/m9-w1/`，结论见 `reports/m9-w1.md`。

## M9 high-bandwidth 10GE tests

高带宽测试计划的 10GE 阶段配置为 `experiments/configs/m9-hb-10ge.json`
（继承 `m9-d3.json` 的主机、接口、数据端口和 TCP 默认值，不新增部署细节），
runner 为 `experiments/scripts/run_m9_hb.py`。runner 在控制端建立远端全后台
队列，支持链路基线、warm-up、协议交错、SHA 校验和 `auto` 实际 transport
记录：

```bash
python3 -I experiments/scripts/run_m9_hb.py --dry-run
python3 -I experiments/scripts/run_m9_hb.py --launch --link-baseline
python3 -I experiments/scripts/run_m9_hb.py --launch --cases HB10-SMOKE
python3 -I experiments/scripts/run_m9_hb.py --launch --cases HB10-LAN
python3 -I experiments/scripts/run_m9_hb.py \
  --launch --cases HB10-WAN --timeout 1200
python3 -I experiments/scripts/run_m9_hb.py --status
python3 -I experiments/scripts/run_m9_hb.py \
  --fetch experiments/results/m9-hb-10ge-lan-<timestamp>
```

`--launch` 会清空远端输出目录，执行完后先 `--fetch` 再启动下一个阶段。
原始结果在 `experiments/results/m9-hb-10ge-*`（不入库）；10GE 一次性结果见
`reports/m9-hb-10ge.md`，常驻 server 对照见
`reports/m9-hb-10ge-persistent.md`，测试计划见
`reports/m9-high-bandwidth-plan.md`。

常驻 server 对照使用 `experiments/configs/m9-hb-10ge-persistent.json`
（继承 10GE 配置，`server_mode=persistent`；需要含常驻实现的静态 musl
二进制）。runner 按接收端和固定 `--transport` 分组启动/停止常驻 server，
每组内通过 `--server-socket` 串行复用，命令示例：

```bash
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-10ge-persistent.json --dry-run
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-10ge-persistent.json \
  --launch --cases HB10-SMOKE
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-10ge-persistent.json \
  --launch --cases HB10-LAN,HB10-WAN --timeout 1200
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-10ge-persistent.json --status
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-10ge-persistent.json \
  --fetch experiments/results/m9-hb-10ge-persistent-<timestamp>
```

## M9 high-bandwidth 50GE tests

高带宽测试计划的 50GE 阶段配置为 `experiments/configs/m9-hb-50ge.json`
（占位主机和不含部署细节；实际主机端点、工作目录和 affinity 由未入库的
本地 override 提供），复用 `experiments/scripts/run_m9_hb.py`。该阶段
固定使用常驻单 server 多连接路径（`server_mode=persistent`、
`persistent_transport_mode=both`，`--transport both` 串行复用；QUIC
N=4/8/16 按 N 分组启动），测试期临时把 bond `xmit_hash_policy` 设为
`layer3+4`，队列结束恢复：

```bash
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-50ge.json --dry-run
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-50ge.json --launch --cases HB50-SMOKE
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-50ge.json \
  --launch --cases HB50-LAN,HB50-SCAN --timeout 1200
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-50ge.json --status
python3 -I experiments/scripts/run_m9_hb.py \
  --config experiments/configs/m9-hb-50ge.json \
  --fetch experiments/results/m9-hb-50ge-formal-<timestamp>
```

原始结果在 `experiments/results/m9-hb-50ge-*`（不入库）；50GE 报告见
`reports/m9-hb-50ge.md`，测试计划见 `reports/m9-high-bandwidth-plan.md`。

## Report template

Copy `reports/TEMPLATE.md` to `reports/<experiment>.md` and fill it in after the
run. Link the raw result directory and the config that produced it.
