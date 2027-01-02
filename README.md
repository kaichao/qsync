# qsync

单文件、高吞吐、可断点续传的点对点文件传输工具，目标文件 10 GB 以上，Linux。
发布产物为静态 musl 单二进制。控制面通过 SSH JSON Lines，数据面为独立的
TCP/QUIC 帧协议；默认 `--protocol auto` 根据发送端 BBR 可用性和 QUIC 探测
选择传输。

当前最新发布：**v0.9.0**（2026-12-25，[发布说明](docs/release-notes-v0.9.0.md)；
静态 musl 产物和 SHA-256 见
[GitHub Release](https://github.com/kaichao/qsync/releases/tag/v0.9.0)）。当前
`main` 分支在 v0.9.0 之后完成了尚未进入发布包的 checkpoint/meta v2、
`--bw-limit`、`qsync receive` SSH 拉取与数据通路扩展/多承载、`qsync send`
多 SSH 隧道等特性，见下方“关键特性”。控制协议仍为 v3，帧格式不变；meta v2 会把
`.meta` 升级为 v2，旧版本 qsync 会以退出码 9 拒绝，两端应使用相同版本。

## 关键特性

以下按当前 `main` 分支汇总；具体参数、边界和操作步骤见
[用户指南](docs/user-guide.md) 及各设计文档。

### 核心传输与协议

- **SSH 控制面 + 独立数据面**：默认 `qsync send` 经 SSH 启动一次性
  `qsync server --stdio`，控制消息走 JSON Lines，数据走独立 TCP/QUIC；每会话
  随机 token 的 `AUTH`、固定 56 B 帧和 BLAKE3 chunk 校验，多连接并行传输
  （`--parallel`，默认 8）。qsync 不实现 node-agent，只要求 SSH 端点能执行
  `qsync server --stdio` 并放行数据端口段。
- **TCP/BBR 与 QUIC**：默认 `--protocol auto`：发送端内核 BBR 可用时使用
  TCP+BBR；不可用时启动 TCP/QUIC 双数据面并探测，QUIC 握手 RTT 高或握手丢包
  时选 QUIC，低 RTT 无丢包时选 TCP。也可用 `--protocol tcp` 或
  `--protocol quic` 显式指定。QUIC 使用临时自签证书，由 SSH 控制面下发
  BLAKE3 证书指纹并 pin；支持 `--quic-connections 1..16`（默认 1）独立连接和
  `--quic-udp-buffer`（默认 64 MiB）总缓冲预算；QUIC 只走直连。
- **IPv4/IPv6 双栈监听**：数据监听默认支持 IPv4/IPv6 双栈；跨机 IPv6、
  防火墙和 NAT 场景尚未实测。
- **进度与完整性**：stderr 输出百分比、速率和 ETA（非 TTY 每 10 秒或每 10%
  输出一行）；`--blake3` 在传输过程中计算源文件 BLAKE3-256 并输出 `b3sum`
  兼容行，要求 `--chunk-size` 为 2 的幂。目标覆盖、端口范围、内存预算和
  超时等由 `--overwrite`、`--port-range`、`--memory-limit`、`--idle-timeout`
  等参数控制。
- **运行模型**：默认每次 `qsync send` 对应一个一次性 server 和 SSH 会话；也可
  由外部通过 SSH 启动常驻 server 并串行复用（见下）。

### 断点续传与持久化

- **可靠落盘与续传**：目标同目录保留 `<dest>.qsync.part` 和
  `<dest>.qsync.meta`；每次提交严格按 `fdatasync(.part) → meta 持久化 →
  ACK_COMMIT` 顺序执行，完成时执行 `fsync(.part) → rename → fsync 目录 →
  删除 .meta → fsync 目录`。重跑同一命令按已提交 chunk 续传，源文件身份
  （size、mtime、inode、device）或参数不匹配时默认报错；确认放弃旧状态用
  `--overwrite`。`.part`/`.meta` 路径和清理语义不变，不产生 sidecar 文件。
- **checkpoint/meta v2 增量持久化（2027-01-02，`main` 分支，尚未发布）**：
  `.meta` 改为单文件 v2 快照 + append-only `QSNJ` 增量日志。常规 checkpoint
  只追加本次 pending chunk 的增量记录（`64 + 40N` 字节）并 `sync_all`，不再
  克隆和编码完整 `TransferMeta`，也不每次重写完整 `.meta`；日志超过
  `max(1 MiB, snapshot_len/2)` 时原子压缩为新的 v2 快照。支持尾部未完成/
  校验失败日志截断恢复、中间损坏报错、进行中的 v1 meta 原子迁移，以及
  `idle_workers` 5 ms 连续空闲宽限期，避免 chunk 间隙过早触发提交；默认
  checkpoint 仍为 16 MiB/100 ms，提交顺序和恢复语义不变。

### 数据通道与网络可达性

- **数据路径选择**：`--data-path auto|direct|ssh|socks5`，默认 `auto`：
  先直连 TCP/QUIC；只有在**零条**直连 TCP 连接成功时才回退 SSH TCP 隧道，
  部分直连成功后失败不混用隧道，直接报错；QUIC 不经 SSH 或 SOCKS5 转发。
- **SSH TCP 隧道与多承载**：`--data-path ssh`（或 `auto` 回退）使用独立
  `ssh -N -L` 进程，复用控制通道的 `--ssh`、目标名、现有 sshd 端口和
  OpenSSH 配置（支持 `~/.ssh/config` 别名和 `ProxyJump`），无需新增服务端
  端口或防火墙规则；需要目标 sshd 允许 TCP 转发。`--ssh-carriers auto|1|2|3`
  默认 `auto = min(3, parallel)`，显式 N 须 `N <= parallel`；`parallel` 条流
  按 `i % N` 轮询分配到最多 3 条独立隧道。隧道启动做 300 ms 稳定检查，主/
  额外隧道启动失败最多重试 3 次并更换本地端口，额外隧道仍失败时降级到已
  建立隧道；禁用压缩，Linux 设置 `PR_SET_PDEATHSIG` 并在退出时 kill/wait。
  启动窗口之后或传输中隧道退出不动态替换/重排，重跑按 `.part`/`.meta`
  续传。
- **接收端 SSH 拉取 `qsync receive`**：接收端主动 SSH 到源端运行隐藏的
  `qsync sender --stdio`，控制走 SSH stdio，数据走独立帧。默认
  `--data-path ssh` 用 `-R 127.0.0.1:R:127.0.0.1:L` 反向 TCP 转发，两端只
  监听 loopback；`--ssh-carriers auto|1|2|3` 支持最多 3 条固定反向承载
  （主 SSH 承载控制与承载 1，额外 `ssh -N -R` 承载 2/3；仅 ssh/auto 回退
  生效，direct 不建反向承载）。显式
  `--data-path direct|auto` 支持源端反向直连接收端 TCP/QUIC，可用
  `--data-bind`、`--data-host`、`--port-range`、`--protocol`、`--quic-*`、
  `--tcp-socket-buffer`，复用 send 的 `flow_balance`、BBR、QUIC 多连接和
  `--write-mode direct`。源端需安装包含隐藏 `sender --stdio` 的同版本
  qsync，默认 ssh/auto 回退还要求源端 sshd 允许 remote forwarding；本地目标
  和 `--overwrite` 始终以本地命令为准。不支持 SOCKS5、常驻 receive、自动
  重连和 `--blake3`；反向承载启动窗口后不动态增删。
- **SOCKS5 外部代理**：`--data-path socks5 --socks5 HOST:PORT` 通过外部
  SOCKS5 TCP `CONNECT` 建立全部数据连接，可选
  `--socks5-user`/`--socks5-password`（RFC 1929，须成对提供）；强制 TCP，
  不探测 QUIC、不回退 SSH 隧道，代理进程由外部管理。`--data-path auto`
  保持既有直连/SSH 回退行为，不会自动改走 SOCKS5。

### 常驻 server 与多次传输

- **常驻 `qsync server`**：`server --control-socket PATH` 前台常驻、
  `server --start` 派生后台进程（`setsid`，日志丢弃）、`server --stop` 停止；
  `--transport tcp|quic|both`（默认 `tcp`）决定提供的数据面；发送端用
  `qsync send --server-socket PATH` 经 SSH `server --attach` 串行复用。
- **隔离与生命周期**：控制入口仅监听本机 Unix socket（权限 0600），不新增
  用户名/密码/token 控制鉴权，依赖 SSH 与同 UID 隔离；同一时间只服务一个
  会话，并发 attach 立即返回 busy；每个会话生成新 token，QUIC 会话独立创建
  并释放证书、UDP socket、endpoint 和 runtime；`--stop` 取消活动会话并保留
  `.part`/`.meta` 供下次续传。`--port-range`、`--quic-connections`、
  `--quic-udp-buffer`、`--checkpoint-*`、`--idle-timeout`、`--write-mode`、
  接收侧 `--tcp-socket-buffer` 等 server 侧参数在常驻进程启动时固定，
  `send --server-socket` 传入非默认值会报配置错误（退出码 2）。不支持并发
  会话或排队、配置热加载、服务管理器和 node-agent 内置管理。

### 带宽限制与性能调优

- **发送端限速 `--bw-limit SIZE`**：对所有连接/stream 共享一个发送端节拍器，
  按 1 MiB 帧的 `CHUNK_DATA` payload 字节限制聚合速率；覆盖 TCP/QUIC、直连、
  SSH 隧道、SOCKS5、`auto` 和 `--server-socket`，`qsync receive` 会把该参数
  转发给源端 sender。未设置时不创建限速器，不影响默认路径；不限制 SSH 控制
  通道，不提供接收端入站强制限速，`qsync server` 不接受该参数，不写入
  `.meta`（续传可直接改速率）。`SIZE` 为字节/秒，例如 `100m` 表示
  100 MiB/s；低速时需同时调大 `--idle-timeout`。
- **接收端提交流水线**：worker 完成 chunk 后登记 pending 并继续读取下一
  chunk，由提交协调路径完成 `fdatasync`、bitmap/hash 更新、meta 持久化和
  `ACK_COMMIT`，使提交等待与下一 chunk 接收重叠；NVMe 真实磁盘 A/B 中
  buffered 模式 XFS 提升 35.3%、ext4 提升 12.6%，direct 模式无显著差异。
- **写路径 `--write-mode buffered|direct`**：默认 `buffered`；`direct` 对
  对齐帧使用 `O_DIRECT`，单 worker、单 chunk、非 4096 对齐尾块及不支持
  `O_DIRECT` 的文件系统自动回退 buffered 并告警，`--verbose` 记录实际生效
  模式；每 worker 增加 1 MiB 对齐缓冲并计入 `--memory-limit`。NVMe 真实验证
  中相对 buffered 提升约 +229.7%～248.1%（XFS）、+179.1%～206.4%（ext4），
  tmpfs 自动回退且持平；常驻 server 需在启动时指定。
- **TCP socket 缓冲与高 BDP 调优**：`--tcp-socket-buffer SIZE` 仅在显式
  传入时请求每个 TCP 数据 socket 的 `SO_SNDBUF`/`SO_RCVBUF`，默认保持 OS
  自动调优，受 `net.core.rmem_max`/`wmem_max` 限制；只影响 TCP，不计入
  内存预算，常驻模式下发送侧与接收侧分别配置。高 BDP WAN 可在目标环境
  验证后显式使用 `--parallel`、`--tcp-socket-buffer`、QUIC
  `--quic-connections`/`--inflight-chunks` 等组合；默认参数和 `auto` 策略
  不变，不自动调参。
- **直连 bond 流均衡**：Linux 发送端多 slave bond 的直连 TCP 多连接场景，
  对 `layer3+4`/未知策略按源端口探测并均衡 slave，对 `layer2+3`/`layer2`
  等策略检测后回退普通连接；不自动修改 bond 或交换机配置。
- **高带宽实测摘要**：10GE LAN TCP/`auto` 约 1.1 GiB/s（接近线速）；
  10GE v0.9.0 混合内核矩阵 158 measured + 50 warmup 全部通过；50GE WAN
  默认/调优矩阵共 183 measured + 61 warmup 全部通过，50GE LAN 32 GiB
  TCP 回归约 3.7/2.5 GiB/s（正向/反向）。详见
  [M9 高带宽 10GE 报告](experiments/reports/m9-hb-10ge.md) 和
  [M9 高带宽 50GE 报告](experiments/reports/m9-hb-50ge.md)。

### 关键默认值

| 参数/行为 | 默认值 |
|---|---|
| `--protocol` | `auto` |
| `--data-path` | `qsync send` 为 `auto`；`qsync receive` 为 `ssh` |
| `--parallel` | 8（1～32） |
| `--chunk-size` | TCP 16 MiB / QUIC 8 MiB（4～64 MiB，1 MiB 对齐） |
| `--inflight-chunks` | TCP 2 / QUIC 1（1～8） |
| `--checkpoint-bytes` / `--checkpoint-interval` | 16 MiB / 100 ms |
| `--quic-connections` / `--quic-udp-buffer` | 1（1～16） / 64 MiB |
| `--write-mode` | `buffered` |
| `--tcp-socket-buffer` | 未设置（保持 OS 自动调优） |
| `--bw-limit` | 未设置（不限速） |
| `--ssh-carriers` | `auto`（`min(3, parallel)`）；显式 `1`/`2`/`3` 须 `N <= parallel` |
| `--memory-limit` | `auto`（`min(MemAvailable×20%, 1 GiB)`） |

`--ssh-carriers` 仅在 `--data-path ssh` 或 `auto` 回退时为 `send` 建立隧道、
为 `qsync receive` 建立反向承载；`direct`/`socks5` 不建隧道。

## 验证状态

- **自动化**：`cargo fmt --all -- --check`、`cargo clippy --workspace
  --all-targets -- -D warnings`、`cargo test --workspace`（当前 296 项，其中
  e2e 76 项）通过；覆盖 TCP/QUIC loopback、fake SSH/SOCKS5 数据通道、
  `auto` 回退、端口重试/降级、多承载、kill -9 续传、meta v2 尾部恢复/迁移/
  压缩、带宽限制和常驻 server。
- **真实路径与性能**：10GE v0.9.0 混合内核矩阵及收尾验证（常驻 server 最小
  回归、SSH/SOCKS5 实路径、SOCKS5 kill -9 续传、iptables 端口段阻断/
  `auto` 回退/放行）通过；50GE LAN 全量回归与 WAN 6 条件默认/调优矩阵通过；
  NVMe 单机 8 GiB 验证了 `--write-mode direct` 与提交流水线收益；真实
  OpenSSH SSH 隧道约 165 MiB/s、SOCKS5 约 163 MiB/s、`qsync receive`
  128 MiB 传输和 512 MiB kill -9 续传通过。
- **待验证/待执行**：checkpoint/meta v2 的 50GE/LAN 回归和 NFS 实机烟测；
  `qsync send` 多 SSH 隧道的真实 OpenSSH 功能/清理/kill -9 与 1 Gbps/多千兆
  吞吐；`qsync receive` 阶段 3 全量回归和 50GE 性能回归；SOCKS5 用户名/
  密码认证、远端代理、异常场景和独立性能基准；常驻 server 的 node-agent
  托管；跨机 IPv6 与物理防火墙/云安全组；50GE NVMe 存储到存储和 200GE。
  详见 [路线图](docs/roadmap.md) 与各设计文档的“待验证项”。

## 安全与已知边界

- 只传单个普通文件；不支持目录、多文件、递归同步、压缩、去重或增量差异。
  不实现自动重连、NAT 穿透/打洞、服务管理器、Web UI、插件框架或运行时
  自适应调参；不做默认全文件校验（`--blake3` 为可选）。
- 默认直连 TCP 数据面为明文；QUIC 使用 TLS 证书 pin；`--data-path ssh` 的
  隧道内数据由 SSH 加密；SOCKS5 不加密（发送端到代理链路和文件内容为
  明文），代理需自行保证可信。`--encrypt` 目前仅支持 `off`。
- 常驻 server 仅通过权限 0600 的本机 Unix socket 控制，不新增用户鉴权，
  socket 访问者或 SSH 账号可提交传输和覆盖目标；不要把 socket 放在共享
  可写目录。常驻会话串行，不跨会话复用 QUIC endpoint。
- SSH 隧道/反向承载和 SOCKS5 只支持 TCP；`--protocol quic` 与
  `--data-path ssh|socks5` 互斥。默认 `auto` 只支持零直连成功时整体回退，
  不混用部分直连和隧道；启动窗口后退出不动态替换隧道。
- 不保留源文件 mode、mtime 或 xattr，目标权限由接收端 umask 决定。
  IPv6 双栈仅在 loopback 自动化测试中验证；跨机 IPv6、防火墙和 NAT 待测。
- 显式 `--protocol quic` 的吞吐在部分 LAN/新内核场景低于 TCP，默认
  `auto` 会在这些场景选 TCP；SSH 隧道和 SOCKS5 定位为可达性/统一代理出口
  路径，不代表 10GE/50GE 线速。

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
[v0.9.0 发布说明](docs/release-notes-v0.9.0.md)。当前 `main` 分支中的
checkpoint/meta v2 等特性尚未包含在 v0.9.0 发布包中，需要使用这些特性时
按仓库源码构建并保持两端一致。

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

常用能力入口：

```bash
# 仅 SSH 可达：多隧道回退（默认 auto）
qsync send /data/source.bin node01:/data/dest.bin --data-path ssh

# 接收端主动 SSH 拉取
qsync receive user@source:/data/source.bin /data/dest.bin

# 常驻 server 复用
qsync server --start --control-socket /tmp/qsync.sock --transport both
qsync send /data/source.bin node01:/data/dest.bin --server-socket /tmp/qsync.sock

# 统一代理出口或发送端限速
qsync send /data/source.bin node01:/data/dest.bin \
  --data-path socks5 --socks5 127.0.0.1:1080 --bw-limit 100m
```

并行数、chunk、内存预算、checkpoint、in-flight、数据路径和其它参数的完整
说明见 [用户指南](docs/user-guide.md) 的“命令行参数”。

重跑同一命令即可续传：目标同目录会保留 `<dest>.qsync.part` 和
`<dest>.qsync.meta`。meta 与源身份或参数不匹配时默认报错；确认放弃旧状态后
加 `--overwrite`。

退出码：2 参数、3 SSH/启动、4 数据连接、5 目标/文件系统、6 协议/校验、7 源变化、
8 空间不足、9 版本/meta 不兼容、10 内部错误、130 Ctrl-C。

## 文档

- [用户指南](docs/user-guide.md)：容器部署、传输、续传、防火墙/NAT、故障排查。
- [完整文档索引](docs/README.md)：阅读顺序、文档分工和实验报告。
- [路线图与决策记录](docs/roadmap.md)：当前缺口、M6 计划、功能取舍。
- [v0.1 实现规格](docs/v0.1-implementation-spec.md)：协议、CLI、meta/checkpoint。
- [checkpoint/meta 持久化优化](docs/checkpoint-meta-optimization.md)：meta v2 增量日志、压缩、迁移和恢复。
- [带宽限制](docs/bandwidth-limit.md)：`--bw-limit` 的计费、范围与边界。
- [SSH 数据通道](docs/ssh-data-channel.md)：`send`/`receive` 的 SSH 隧道、多承载和验证记录。
- [qsync receive 数据通路优化](docs/receive-data-path-optimization.md)：直连/QUIC 与反向多承载。
- [常驻 server（TCP/QUIC）](docs/persistent-server.md)：控制 socket、串行会话、QUIC 会话和安全边界。
- [QUIC 数据面](docs/quic-data-plane.md)：协议 v3、QUIC 选择策略、多连接和风险。
- [SOCKS5 数据通道](docs/socks5-data-path.md)：外部代理流程和边界。
- [写路径优化](docs/write-path-optimization.md)：`--write-mode`、提交流水线和验证依据。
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
