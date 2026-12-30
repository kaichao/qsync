# qsync

单文件、高吞吐、可断点续传的点对点文件传输工具。目标文件 10 GB 以上，Linux。
默认 `--protocol auto`：发送端能用 BBR 时走 TCP+BBR；不能用时启动 TCP/QUIC
双数据面并探测，RTT 高或握手丢包选 QUIC，低 RTT 无丢包选 TCP。也可用
`--protocol tcp` 或 `--protocol quic` 显式指定（QUIC 面向无法启用内核 BBR
的 WAN 发送端）。

当前版本：v0.9.0（2026-12-25，见
[docs/release-notes-v0.9.0.md](docs/release-notes-v0.9.0.md)）；上一发布为
v0.3.0。静态 musl 产物和 SHA-256 见
[GitHub Release](https://github.com/kaichao/qsync/releases/tag/v0.9.0)。
v0.9.0 在 v0.3.0 基础上加入常驻 server（TCP/QUIC）、SSH/SOCKS5
数据通道回退、可选 `--tcp-socket-buffer`、`--write-mode direct`、接收端
提交流水线和直连 TCP bond 自适应流均衡；控制协议仍为 v3，默认
`--protocol auto`、`--write-mode buffered` 和一次性 server 路径不变。
高延时 WAN 默认要求发送端内核 >= 4.9 并启用 BBR（见用户指南“性能与调参”）；
无法启用 BBR 的老内核由 `auto` 选 QUIC，也可用 `--protocol quic` 显式指定。
物理 10GE 的 tmpfs 目标约
1119 MiB/s（接近线速），`/data` 磁盘目标约 750 MiB/s；容器 tmpfs 约
2.17 GiB/s，10 GiB 磁盘约 740 MiB/s。
高带宽验证（tmpfs 数据）：10GE v0.9.0 混合内核补全矩阵（LAN 默认/扩展
扫描、WAN 正向与反向 6 条件、老内核 CUBIC 慢速点）158 measured + 50
warmup 全部通过（2026-12-25/26）：LAN 默认 TCP/`auto` 约 1115–1121
MiB/s、QUIC N=1 222.7/226.5；LAN 扫描 QUIC N8 正向/反向 609.5/1080.4、
TCP P32 1121.1/1119.0；WAN 正向 TCP+BBR 56.2–202.9、QUIC N=1
58.8–169.9；WAN 反向 `auto` 全条件选 QUIC，`quic`/`auto`
65.6–147.8 MiB/s；老内核 CUBIC 反向 0.01% 为 135.5/64.6，0.1%/1% 仅
8.4/1.8/5.6/1.0 MiB/s。10GE 收尾验证（v0.9.0 常驻 server 最小回归
11 measured + 11 warmup、SSH/SOCKS5 实路径、SOCKS5 kill -9 续传、
iptables 端口段阻断/`auto` 回退/放行）全部通过（2026-12-26）：常驻与
一次性差异 -2.1% 到 +1.8%，SSH/SOCKS5 约 165/163 MiB/s，续传复用
8 chunks。10GE 常驻 server 与一次性 server 对照 72/72
正式测量通过，未发现系统性差异（2026-12-16）。整套 50GE
矩阵（LAN 全量回归与 WAN 6 条件默认/调优矩阵，100/200 ms ×
0.01%/0.1%/1%）共 183 measured + 61 warmup 全部通过（2026-12-24）：
默认 WAN TCP P8 56.8–205.1、QUIC N1 75.4–256.1 MiB/s；显式调优 TCP
（`--parallel 16 --tcp-socket-buffer 32MiB`）884.7–2643.9、调优 QUIC
（`--quic-connections 8 --parallel 32 --inflight-chunks 2`）
578.4–1358.7 MiB/s；`auto` 全条件选 TCP+BBR。50GE LAN 当前二进制
32 GiB 回归 TCP 正向/反向 3743.8/2486.8 MiB/s，P1/P1B A/B 未发现代码
回归（绝对吞吐随会话/节点状态变化）。2026-12-25 最小回归 5/5 measured
通过（WAN 与 16h 基线一致，tmpfs direct 自动回退日志验证通过）。
独立 NVMe 单机验证（8 GiB）：`--write-mode direct` 相对 buffered 在
XFS 提升 +229.7%–248.1%、ext4 +179.1%–206.4%，tmpfs 自动回退且持平；
commit 流水线在 buffered 模式 XFS +35.3%、ext4 +12.6%，direct 无显著
差异，保留流水线。50GE WAN 反向/老内核 CUBIC、50GE NVMe 存储到存储和
200GE 尚未完成或受环境限制。
详见 [M9 高带宽 10GE 报告](experiments/reports/m9-hb-10ge.md)、
[常驻 server 对照报告](experiments/reports/m9-hb-10ge-persistent.md)、
[M9 高带宽 50GE 报告](experiments/reports/m9-hb-50ge.md)。

qsync 的主要运行形式是**容器内的 qsync 进程**；计算框架的 node-agent 不属于
qsync。qsync 只要求 SSH 端点能执行 `qsync server --stdio`，并放行数据端口段。
默认 `qsync send` 通过 SSH 启动一次性的 `qsync server`，传输结束后 server
退出；多次 send 对应多个 SSH 会话和多个 server 进程。可选常驻 server 支持
TCP/QUIC，通过本机 Unix socket 串行复用多次传输，见
[常驻 server（TCP/QUIC）](docs/persistent-server.md)。

## 安装

从 GitHub Release 下载静态 musl 二进制：

```bash
VERSION=v0.9.0
BASE=https://github.com/kaichao/qsync/releases/download/$VERSION
curl -LO "$BASE/qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
curl -LO "$BASE/SHA256SUMS"
sha256sum -c SHA256SUMS
tar -xzf "qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
install -m 0755 qsync /usr/local/bin/qsync
```

发送端和接收端应使用相同版本。产物说明和校验方式见
[v0.9.0 发布说明](docs/release-notes-v0.9.0.md)。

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

可选能力：

- 多次传输复用：常驻 server（TCP/QUIC），见 [常驻 server](docs/persistent-server.md)。
- 仅 SSH 可达：`--data-path ssh`，或默认 `--data-path auto` 在直连零连接成功时
  回退 SSH TCP 隧道；只有 TCP 经隧道。
- 反向网络受限（仅接收端能 SSH 到源端，开发中/Unreleased）：
  `qsync receive <user@host:/path> <local-dest>` 经 SSH `-R` 反向 TCP 转发
  拉取并支持续传；只支持 TCP，要求源端安装包含隐藏 `sender --stdio` 的同版本
  qsync，详见用户指南 3.5.1。
- 统一代理出口：`--data-path socks5 --socks5 HOST:PORT`（仅 TCP；不加密，
  代理由外部管理）。
- 高速本地存储：`--write-mode direct`（默认 buffered；不支持的 FS/非对齐
  尾块自动回退，详见用户指南）。
- 高 BDP TCP 路径：显式 `--tcp-socket-buffer 32MiB --parallel 16`，默认保持
  OS 自动调优；完整说明和边界见用户指南“性能与调参”。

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
