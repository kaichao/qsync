# qsync v0.9.0 发布说明

qsync v0.9.0 在 v0.3.0 基础上补齐了多次传输复用、仅 SSH 可达和统一代理出口
等部署能力，并加入显式高 BDP TCP 调优、NVMe 直接 I/O 写路径和接收端提交
流水线。默认行为保持兼容：`--protocol auto`、`--quic-connections 1`、
`--write-mode buffered`、未设置 `--tcp-socket-buffer` 时的 OS 自动调优以及
一次性 `server --stdio` 路径均未改变。

## 产物

| 文件 | 说明 |
|---|---|
| `qsync-v0.9.0-x86_64-unknown-linux-musl.tar.gz` | 静态链接二进制、许可证、第三方声明和文档 |
| `SHA256SUMS` | tarball 的 SHA-256 校验和 |

tarball 包含 `qsync`、`LICENSE-MIT`、`THIRD_PARTY_LICENSES.md`、`README.md`、
`docs/user-guide.md` 和本发布说明。

## 兼容性

- 控制协议仍为 v3，与 v0.3.0 相同；56 B 帧、BLAKE3 校验、`.meta` 布局和
  checkpoint/续传语义未变。本版未做跨版本混跑矩阵；新增参数需要两端识别，
  建议发送端和接收端同时升级到 v0.9.0，升级前停止旧传输。
- 默认参数不变：`--parallel 8`、`--protocol auto`、`--quic-connections 1`、
  `--write-mode buffered`；未指定 `--tcp-socket-buffer` 时保持 OS 自动调优。
- 默认 server 仍为一次性 `qsync server --stdio`；常驻 server 为可选能力。
- `--data-path auto` 成为默认数据通道路径：直连 TCP 正常时与旧版行为一致；
  仅当零条直连 TCP 连接成功时才回退独立 SSH TCP 隧道。

## 本版变更

- **常驻 server（TCP / QUIC）**：新增 `qsync server --control-socket PATH`
  前台常驻模式、`--start` 后台启动、`--stop` 停止，以及
  `qsync send --server-socket PATH` 经 SSH `server --attach` 串行复用同一
  server。控制入口是权限 0600 的本机 Unix socket，不新增鉴权；会话串行，
  并发 attach 立即返回 busy（退出码 4），`--stop` 取消活动会话并保留
  `.part`/`.meta`。`--transport tcp|quic|both` 支持 QUIC；每次会话独立创建
  证书、UDP socket、QUIC endpoint 和 runtime，结束后释放端口。详细语义见
  [常驻 server 设计与边界](persistent-server.md)。
- **SSH 数据通道回退**：`--data-path auto|direct|ssh`。当 SSH 控制通道可达
  但数据端口无法直连时，`auto` 支持在零条直连连接成功时回退独立的
  `ssh -N -L` TCP 隧道，复用现有 sshd 端口、SSH config 别名和 `ProxyJump`；
  直连成功时不启动隧道，部分直连成功后失败不混用两条路径。`ssh` 强制
  隧道并只支持 TCP；隧道禁用压缩，Linux 上设置 `PR_SET_PDEATHSIG` 清理
  异常退出时遗留的 `ssh -N`。设计见
  [SSH 数据通道设计](ssh-data-channel.md)。
- **SOCKS5 数据通道**：新增 `--data-path socks5`、`--socks5 HOST:PORT` 及
  可选 `--socks5-user`/`--socks5-password`（RFC 1928 `CONNECT`、RFC 1929
  认证）。每条 `--parallel` 数据连接经外部代理建立 TCP 连接，支持
  IPv4/IPv6/域名目标；强制 TCP、不探测 QUIC、不回退 SSH 隧道。密码在调试
  输出中脱敏，loopback 代理连接不设置 BBR。设计见
  [SOCKS5 数据通道设计](socks5-data-path.md)。
- **高 BDP TCP 调优**：新增 `--tcp-socket-buffer SIZE`，为每条 TCP 数据
  socket 请求 `SO_SNDBUF`/`SO_RCVBUF`。默认不设置，保持 OS 自动调优；
  内核截断或设置失败时记录告警，不修改 sysctl；只影响 TCP，不计入
  `--memory-limit`。一次性 server 由 `send` 透传，常驻 server 的接收侧在
  启动时固定、发送侧由 `send` 指定。
- **接收端直接 I/O 写路径**：新增 `--write-mode buffered|direct`（默认
  buffered）。`direct` 对符合条件的多 worker、多 chunk 传输使用对齐
  `O_DIRECT` 写；单 worker、单 chunk、非 4096 对齐尾块、不支持
  `O_DIRECT` 的文件系统（例如 tmpfs）自动回退 buffered，运行中遇到不支持
  错误也会降级并重试当前帧。每 worker 增加 1 MiB 对齐缓冲并计入
  `--memory-limit`；`--verbose` 记录请求与实际生效模式。协议、`.meta`、
  checkpoint/续传语义不变。
- **接收端提交流水线**：worker 完成 chunk 后只登记 pending 并继续读取下一
  chunk，由提交协调线程完成 `fdatasync`、bitmap/hash、meta 持久化和
  `ACK_COMMIT`；持久化顺序和默认 checkpoint 参数不变，真实 NVMe 上
  buffered 模式吞吐提升。
- **直连 TCP bond 自适应流均衡**：Linux 多 slave bond 且 `--parallel > 1`
  时，对 `layer3+4`/未知哈希策略按源端口探测并尽量均分连接；
  `layer2+3`/`layer2` 等策略检测后透明回退。不自动配置或绑定额外源 IP，
  不修改 bond 或交换机配置。

## 发布验证摘要

完整数据、配置和限制见各实验报告；以下为发布说明摘要。

### 自动化与真实路径

- workspace 的 `fmt`、`clippy`、单元/集成测试和静态 musl 构建通过；
  loopback e2e 覆盖 TCP/QUIC、续传、SSH 隧道与 SOCKS5 fake 路径、常驻
  server 串行会话/busy/kill -9/stop 续传。
- 真实 OpenSSH 容器和跨机 10GE 验证完成：显式 SSH 隧道、`auto` 回退、
  SSH config 别名、`ProxyJump`、`AllowTcpForwarding` 禁用错误路径、1 GiB
  kill -9 续传和 10 GiB 传输；常驻 server 的 TCP/QUIC 连续会话、busy、
  kill -9 与 stop/restart 续传，10 GiB SHA-256 通过。

### 高带宽验证

- 50GE WAN 6 条件（100/200 ms × 0.01%/0.1%/1%，32 GiB，warmup 1 +
  measured 3）：
  - 默认 TCP P8：205.1/186.3/127.9/95.6/84.2/56.8 MiB/s；
  - 默认 QUIC N=1：256.1/195.6/149.1/131.4/99.1/75.4 MiB/s；
    `auto` 全条件选 TCP+BBR；
  - 显式调优 TCP（`--parallel 16 --tcp-socket-buffer 32MiB`）：
    2627.8/2324.1/1744.2/1570.0/1264.8/884.7 MiB/s；
  - 显式调优 QUIC（`--quic-connections 8 --parallel 32
    --inflight-chunks 2`）：1358.7/1290.1/1099.6/980.8/713.6/578.4
    MiB/s。
- 50GE 16 小时矩阵合计 183 measured + 61 warmup 全部通过，覆盖默认/调优
  WAN 正式矩阵和 LAN 全量回归；2026-12-25 最小回归 5/5 measured 通过，
  覆盖 C2 写模式、调优 TCP/QUIC 和 tmpfs direct 自动回退。
- 10GE LAN 双向 TCP+BBR/`auto` 约 1115–1121 MiB/s；常驻 server 与一次性
  server 的 10GE 对照 72/72 正式测量通过，未发现系统性吞吐差异。

### NVMe 真实磁盘 A/B（8 GiB loopback，P4/P8/P16，warmup 1 + measured 3）

- `--write-mode direct` 相对 buffered：XFS
  1778.1/1977.0/1917.0 → 6076.6/6517.2/6673.6 MiB/s（+229.7%–248.1%）；
  ext4 1226.6/1187.6/1126.8 → 3423.0/3394.3/3452.2 MiB/s
  （+179.1%–206.4%）；tmpfs P8 6965.3 → 6964.7 MiB/s（-0.0%，自动回退）。
- commit 流水线 A/B：buffered 模式 XFS 1944.3 vs 1436.7 MiB/s（+35.3%）、
  ext4 1191.1 vs 1058.0 MiB/s（+12.6%）；direct 模式 XFS 6847.4 vs
  6844.7（0.0%）、ext4 3351.1 vs 3326.3（+0.7%）。保留当前流水线。

## 场景建议

- **默认场景**：保持 `--protocol auto` 和默认参数；可直连时优先直连 TCP+BBR，
  老内核发送端由 `auto` 选择 QUIC。
- **仅 SSH 可达**：使用 `--data-path ssh`，或让默认 `auto` 在直连全部失败时
  回退 SSH TCP 隧道；隧道吞吐明显低于直连，只作为可达性保底。
- **统一代理出口**：使用 `--data-path socks5 --socks5 HOST:PORT`，需要认证时
  加 `--socks5-user`/`--socks5-password`；代理进程由用户/环境管理。
- **多次传输复用**：用常驻 server（`server --start --control-socket ...`）和
  `send --server-socket ...`；服务端参数在常驻进程启动时固定，QUIC 需放行
  UDP 端口段。
- **NVMe/高速本地存储**：目标为 XFS/ext4 等支持 `O_DIRECT` 的文件系统且
  多 worker 时，可显式使用 `--write-mode direct`；慢盘/网络文件系统请先
  自行验证。默认仍为 buffered。
- **高 BDP TCP 路径**：显式使用 `--tcp-socket-buffer 32MiB` 并按路径调整
  `--parallel 16`（常驻 server 需在启动时同时指定接收侧 buffer）；需确保
  两端 `net.core.rmem_max`/`wmem_max` 足够。默认值不变。
- **高 BDP QUIC 路径**：无 BBR 发送端或明确需要 QUIC 时，可用
  `--quic-connections 8 --parallel 32 --inflight-chunks 2`；默认参数不变。

## 安装

```bash
VERSION=v0.9.0
BASE=https://github.com/kaichao/qsync/releases/download/$VERSION
curl -LO "$BASE/qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
curl -LO "$BASE/SHA256SUMS"
sha256sum -c SHA256SUMS
tar -xzf "qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
install -m 0755 qsync /usr/local/bin/qsync
```

发送端和接收端应使用相同版本。接收端无法写入 `/usr/local/bin` 时，把二进制
放到用户目录，并通过 `--remote-bin` 指定绝对路径。完整安装和部署步骤见
[用户指南](user-guide.md)。

## 快速开始

```bash
# 默认 auto：新内核走 TCP+BBR，无 BBR 的 WAN 发送端探测后选 QUIC 或 TCP
qsync send /data/source.bin user@node01:/data/dest.bin \
  --port-range 41000-41010 \
  --remote-bin /usr/local/bin/qsync

# 仅 SSH 可达：强制 TCP 经 SSH 隧道
qsync send /data/source.bin user@node01:/data/dest.bin \
  --data-path ssh \
  --remote-bin /usr/local/bin/qsync

# 统一代理出口
qsync send /data/source.bin user@node01:/data/dest.bin \
  --data-path socks5 --socks5 127.0.0.1:1080 \
  --remote-bin /usr/local/bin/qsync

# 多次传输复用常驻 server
ssh node01 "qsync server --start --control-socket /tmp/qsync.sock \
  --transport both --port-range 41000-41010"
qsync send /data/source.bin node01:/data/dest.bin \
  --server-socket /tmp/qsync.sock --protocol auto

# NVMe 本地目标：显式 direct 写
qsync send /data/source.bin user@node01:/data/dest.bin \
  --write-mode direct --remote-bin /usr/local/bin/qsync
```

防火墙或 NAT 需要放行同一数据端口段的 TCP 和 UDP；显式 `--protocol tcp`
只需要 TCP，显式 `--protocol quic` 只需要 UDP。使用 `--data-path ssh` 时
目标 sshd 需要允许 TCP 端口转发；SOCKS5 路径由外部代理转发，qsync 不管理
代理进程。

## 安全边界

- QUIC 数据面使用 TLS 1.3 加密；每次启动生成临时自签证书，证书指纹经 SSH
  控制面下发并 pin。
- 直连 TCP 数据面为明文，token 和文件内容也以明文传输；SSH 隧道加密隧道内
  的 TCP 数据；SOCKS5 不加密，发送端到代理为明文 TCP。
- `auto` 可能选择或回退到明文 TCP。不可信网络需要强制加密时使用
  `--protocol quic`、SSH 隧道，或用 VPN/受控隧道承载整个连接。
- SOCKS5 的 `--socks5-password` 会出现在命令行参数中，仅对调试输出做了
  脱敏，需注意进程可见性。
- 常驻 server 的控制入口是本机 Unix socket（0600），依赖 SSH 与本机用户
  权限隔离，不新增用户名/密码/token 鉴权；不要把 socket 放到其他用户可写
  的目录。

## 支持平台与已知限制

- Linux x86_64，静态 musl 二进制；控制面使用外部 OpenSSH。
- 只传单个普通文件；不支持目录、多文件、压缩、去重、增量同步、自动重连、
  NAT 穿透或 `qsync receive`。
- 常驻 server 只支持串行会话，并发 attach 立即返回 busy，不做排队；`--start`
  后台日志丢弃；未做 node-agent 托管和多实例验证。
- SSH 数据通道只支持 TCP，要求目标 sshd 允许端口转发，吞吐受单个 SSH 连接
  限制；物理硬件防火墙/云安全组验证待执行（2026-12-26 已在 10GE 双机用
  接收端 iptables 验证端口段阻断/`auto` 回退/放行）。
- SOCKS5 只支持 TCP `CONNECT`，不支持 UDP/QUIC；2026-12-26 已用本机
  OpenSSH `ssh -N -D` 真实 SOCKS5 代理验证 1 GiB 传输和 kill -9 续传；
  用户名/密码认证、远端代理、异常场景和正式性能基准待执行。
- `--write-mode direct` 仅对满足条件且支持 `O_DIRECT` 的文件系统生效，慢盘/
  网络文件系统请先自行验证；默认仍为 buffered。
- 高 BDP 调优参数和数值来自特定实验环境，仅作为显式调优示例，不写入默认值
  或 `auto` 策略；50GE WAN 反向、老内核 CUBIC、50GE NVMe 存储到存储和
  200GE 尚未完成或受环境限制（10GE 补全矩阵已于 2026-12-25/26 完成，见
  [10GE 报告](../experiments/reports/m9-hb-10ge.md) §10）。
- 控制协议 v3 与 v0.3.0 相同，但本版未验证跨版本混跑矩阵；升级前停止旧
  传输并同时升级两端。
- IPv6 双栈只在 loopback 自动化测试中验证；跨机 IPv6 路径、防火墙和 NAT
  场景尚未实测。
- 不做默认全文件校验；正确性依赖帧/chunk 校验和最终提交语义。

## 验证与文档

- [用户指南](user-guide.md)
- [常驻 server 设计与边界](persistent-server.md)
- [SSH 数据通道设计](ssh-data-channel.md)
- [SOCKS5 数据通道设计](socks5-data-path.md)
- [接收端写路径优化方案](write-path-optimization.md)
- [M9 高带宽 10GE 报告](../experiments/reports/m9-hb-10ge.md)
- [M9 高带宽 50GE 报告](../experiments/reports/m9-hb-50ge.md)
- [变更记录](../CHANGELOG.md)
