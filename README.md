# qsync

单文件、高吞吐、可断点续传的点对点文件传输工具。目标文件 10 GB 以上，Linux。
默认 `--protocol auto`：发送端能用 BBR 时走 TCP+BBR；不能用时启动 TCP/QUIC
双数据面并探测，RTT 高或握手丢包选 QUIC，低 RTT 无丢包选 TCP。也可用
`--protocol tcp` 或 `--protocol quic` 显式指定（QUIC 面向无法启用内核 BBR
的 WAN 发送端）。

当前状态：v0.3.0 已于 2026-12-14 发布（多连接 QUIC，见
[docs/release-notes-v0.3.0.md](docs/release-notes-v0.3.0.md)）；上一发布为
v0.2.0。静态 musl 产物和 SHA-256 见
[GitHub Release](https://github.com/kaichao/qsync/releases/tag/v0.3.0)。
控制协议 v3 与 v0.2.0 不兼容，发送端和接收端必须同时升级。
D3 发布验证完成（2026-12-14）：10GE LAN 新内核接收端 10 GiB N=8 为
1076.0 MiB/s，老内核 3.10 接收端 519–537（inflight 4 588）；D-G1
通过，D-G2 10 GiB N=4 为 94.9% 边界。默认 `--quic-connections 1`
和 `auto` 策略不变。
高延时 WAN 默认要求发送端内核 >= 4.9 并启用 BBR（见用户指南“性能与调参”）；
无法启用 BBR 的老内核由 `auto` 选 QUIC，也可用 `--protocol quic` 显式指定。
物理 10GE 的 tmpfs 目标约
1119 MiB/s（接近线速），`/data` 磁盘目标约 750 MiB/s；容器 tmpfs 约
2.17 GiB/s，10 GiB 磁盘约 740 MiB/s。
高带宽测试 10GE 阶段完成（2026-12-16，v0.3.0 发布二进制、10 GiB tmpfs）：
LAN TCP+BBR/`auto` 约 1115–1121 MiB/s，QUIC N=1 为 216.5/229.0 MiB/s；
WAN 正向 6 条件结果见
[M9 高带宽 10GE 报告](experiments/reports/m9-hb-10ge.md)。
常驻 server 与一次性 server 的 10GE 完整对照完成（2026-12-16）：
72/72 正式测量通过，逐项吞吐中位数变化的中位数为 -0.06%，无系统性差异，
详见 [常驻 server 对照报告](experiments/reports/m9-hb-10ge-persistent.md)。
高带宽测试 50GE 阶段完成（2026-12-18，常驻单 server 多连接，32 GiB tmpfs）：
LAN 正向 TCP/`auto` 中位数 3678.5/3213.7 MiB/s（全部选 TCP+BBR），
反向 TCP 2182.6；QUIC N=1 正向 494.1、N=8 多连接 2098.8 MiB/s；
39/39 正式测量通过。接收端诊断、netem v3 与发送侧突发丢包定位
（2026-12-21）：源端口均衡流 + UDP GRO 的无 netem 接收基线达到 47.0Gbps
（约 48.4Gbps wire）、0–0.002% 丢包；netem 下发送侧突发丢包已定位为
A bond slave 叶子 `fq_codel` 的 CoDel AQM 丢弃（增大 limit/memory 无效，
放宽/关闭 CoDel 或改用 `pfifo` 叶子可消除），剩余为 netem 0.01% 的
GSO 46 分段粒度丢包和 B 端 NIC `rx_discards_phy`（0.014–0.019%，无
netem baseline 0.037–0.076%）；50GE WAN 正式矩阵暂未启动。
50GE LAN 性能优化阶段（2026-12-22）完成 profiling、tmpfs 微基准、
mmap 写路径实验、磁盘/tmpfs 与 checkpoint 对照、本地存储评估和传输层
bond 自适应流均衡（`layer3+4`/未知策略按源端口探测，`layer2+3`/
`layer2` 检测后回退）：mmap 写路径因普通磁盘回退、未验证 NVMe，随后
已移除并恢复 `pwrite`；32 GiB tmpfs 下均衡后各并行度 slave 约 50/50，
FWD-P16 中位 5234.2 MiB/s（约 iperf3 基线 93%）、REV-P8 提升 26.4%；
当前节点磁盘写仅约 0.4–0.6 GB/s，50GE 存储到存储后续需本地 NVMe。
截至 2026-12-22，50GE 完整实验矩阵尚未完成：仅完成 32 GiB LAN 基线
39/39 和优化后 TCP 流均衡子集（21+21 measured）；优化后未重跑完整 LAN
矩阵，50GE WAN 正式矩阵未启动（仅 netem/rxdiag/txdiag 可行性诊断，无
qsync WAN 结论），NVMe 存储到存储测试未执行；50GE/LAG/NVMe/多常驻
server 并发等环境专项暂不启动。
详见 [M9 高带宽 50GE 报告](experiments/reports/m9-hb-50ge.md)。

qsync 的主要运行形式是**容器内的 qsync 进程**；计算框架的 node-agent 不属于
qsync。qsync 只要求 SSH 端点能执行 `qsync server --stdio`，并放行数据端口段。
默认 `qsync send` 通过 SSH 启动一次性的 `qsync server`，传输结束后 server
退出；多次 send 对应多个 SSH 会话和多个 server 进程。可选常驻 server 支持
TCP/QUIC，通过本机 Unix socket 串行复用多次传输，见
[常驻 server（TCP/QUIC）](docs/persistent-server.md)。

## 安装

从 GitHub Release 下载静态 musl 二进制：

```bash
VERSION=v0.3.0
BASE=https://github.com/kaichao/qsync/releases/download/$VERSION
curl -LO "$BASE/qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
curl -LO "$BASE/SHA256SUMS"
sha256sum -c SHA256SUMS
tar -xzf "qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
install -m 0755 qsync /usr/local/bin/qsync
```

发送端和接收端应使用相同版本。产物说明和校验方式见
[v0.3.0 发布说明](docs/release-notes-v0.3.0.md)。

## 快速开始（容器优先）

前提：接收端有宿主 sshd 或 node-agent 内置 sshd，且能执行 `qsync`；发送端
容器包含 `qsync` 和 OpenSSH client。

```bash
# 构建发送端镜像
docker build --target runtime -t qsync:dev .

# 发送；源文件挂载到 /data，SSH 配置/密钥挂载到 /root/.ssh
docker run --rm \
  -v "$PWD:/data:ro" \
  -v "$HOME/.ssh:/root/.ssh:ro" \
  qsync:dev send /data/source.bin user@node01:/data/dest.bin \
  --remote-bin /usr/local/bin/qsync \
  --port-range 41000-41010
```

如果 receiver 是同一 Docker network 中的 node-agent 容器，可直接使用服务名；
如果 SSH 端口映射到宿主机，用 `~/.ssh/config` 的 `Host/Port` 配置。qsync 当前
没有 `--ssh-port` 参数。

宿主机二进制兜底：

```bash
qsync send /data/source.bin user@node01:/data/dest.bin \
  --parallel 8 --chunk-size 16MiB --port-range 41000-41010
```

并行数、chunk、内存预算、checkpoint、in-flight 和超时的完整参数见
[用户指南](docs/user-guide.md) 的“命令行参数”。

重跑同一命令即可续传：目标同目录会保留 `<dest>.qsync.part` 和
`<dest>.qsync.meta`。meta 与源身份或参数不匹配时默认报错；确认放弃旧状态后
加 `--overwrite`。

退出码：2 参数、3 SSH/启动、4 数据连接、5 目标/文件系统、6 协议/校验、7 源变化、
8 空间不足、9 版本/meta 不兼容、10 内部错误、130 Ctrl-C。

## 文档

- [用户指南](docs/user-guide.md)：容器部署、传输、续传、防火墙/NAT、故障排查。
- [路线图与决策记录](docs/roadmap.md)：当前缺口、M6 计划、功能取舍。
- [常驻 server（TCP/QUIC）](docs/persistent-server.md)：控制 socket、串行会话、QUIC 会话和安全边界。
- [完整文档索引](docs/README.md)：阅读顺序、文档分工和实验报告。
- [v0.1 实现规格](docs/v0.1-implementation-spec.md)：协议、CLI、meta/checkpoint。
- [项目目录规划](docs/project-layout.md)：目录边界和多阶段原型规则。
- [编码代理规范](AGENTS.md)：构建、测试、协议和 Git 规则。
- [实验说明](experiments/README.md)：M1～M5 实验脚本和报告。

## 构建

Docker 构建不要求宿主机安装 Rust：

```bash
docker build --target runtime -t qsync:dev .
```

宿主机有 Rust 时：

```bash
cargo build --release -p qsync
```

需要代理时给 builder 传参，代理不会进入运行镜像：

```bash
docker build --target runtime \
  --build-arg HTTP_PROXY=http://10.255.129.20:8118 \
  --build-arg HTTPS_PROXY=http://10.255.129.20:8118 \
  -t qsync:dev .
```

原型/实验镜像：`proto-runtime`、`m1-runtime`、`m3-runtime`、`m5-runtime`。
完整 target 列表和 M5 真实 sshd 镜像用法见
[项目目录规划](docs/project-layout.md) 和 [实验说明](experiments/README.md)。

## 目录

```text
crates/qsync-core   数据平面库：chunk、调度、帧协议、checkpoint、传输引擎
crates/qsync        生产二进制：CLI、SSH、JSON 控制协议、server
prototypes          M1/M2/M3 原型，不进入发布构建
experiments         实验配置、脚本、报告；原始结果不入库
scripts             开发与测试数据生成脚本
testdata            大文件测试数据（不入库）
```

## 许可证

MIT。许可证全文见 [LICENSE-MIT](LICENSE-MIT)。第三方依赖及其许可证、quinn-proto
中 BBR 代码的 BSD 声明见 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。
