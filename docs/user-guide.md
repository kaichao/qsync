# qsync 用户指南

本指南面向使用 qsync 传输大文件的用户。它覆盖容器优先的部署方式、一次传输、
断点续传、防火墙/NAT 和常见故障。协议、meta 布局和内部状态机见
[v0.1 实现规格](v0.1-implementation-spec.md)；计划和边界见
[路线图](roadmap.md)。

## 1. 适用场景

qsync 用于**两个节点之间传输一个普通文件**，目标大小 10 GB 以上：

- Linux x86_64；
- 数据面 IPv4/IPv6 双栈；TCP 为明文，显式 QUIC 使用 TLS 1.3；
- 默认用于可信局域网；不可信网络应使用 QUIC 或 VPN/受控隧道；
- 接收端有可用的 SSH 端点（宿主 sshd 或计算框架的 node-agent 内置 sshd）；
- 发送端和接收端都使用兼容版本的 `qsync`。

v0.1 不做目录、多文件、压缩、增量、去重、自动重连、NAT 穿透、服务管理器
或 Web UI。需要多次传输复用时可选用 3.7 节的常驻 server（TCP/QUIC）；默认仍是
一次性 server。

## 2. 运行模型

qsync 的主要运行形式是**容器内的 qsync 进程**。宿主机二进制可以用于调试和
兜底，但不是推荐入口。

```text
sender 容器                                receiver
┌─────────────────────────┐               ┌─────────────────────────┐
│ qsync + openssh-client  │  SSH 控制面   │ 宿主 sshd 或 node-agent │
│ 挂载源文件              │ ────────────▶ │ 内置 sshd               │
│                         │               │ qsync                   │
│                         │  TCP 数据面   │ 挂载目标目录            │
│                         │ ════════════▶ │                         │
└─────────────────────────┘               └─────────────────────────┘
```

- **控制面**：`qsync send` 通过 SSH 启动远端
  `qsync server --stdio`，交换 `ready`/`file_info`/`config`/`finish`/`result`。
- **数据面**：独立 TCP 连接，传输帧、BLAKE3 校验、ACK 和 checkpoint；默认
  直连，也可经 SSH TCP 隧道或外部 SOCKS5 代理（仅 TCP）。
- **server 生命周期**：默认每次 `qsync send` 显式启动一个一次性的
  `qsync server --stdio`；本次传输结束后退出。server 启动由 qsync 负责，不交给
  node-agent 代管。从协议顺序看，server 先启动并返回 `ready`，之后才建立数据
  通道；从命令入口看，这两步都由 `qsync send` 驱动，编排脚本不需要单独启动
  server。多次 `qsync send` 对应多个 SSH 会话和多个 server 进程。也可由
  node-agent/外部程序或 SSH 控制信道启动常驻 server（TCP/QUIC），配合
  `--server-socket` 串行复用；见 3.7 节。
- **node-agent**：属于计算框架，不属于 qsync。qsync 只要求它提供可执行
  `qsync server --stdio` 的 SSH 端点，并放行数据端口段；qsync 不设计、
  不实现 node-agent，也不要求它代理数据面。

## 3. 准备

### 3.1 qsync 二进制或镜像

发送端需要 `qsync` 和 OpenSSH client。接收端需要 `qsync`，并在 SSH 登录后的
`PATH` 中可执行，或通过 `--remote-bin` 指定绝对路径。

从发布 tarball 安装（推荐）：

```bash
VERSION=v0.9.0
BASE=https://github.com/kaichao/qsync/releases/download/$VERSION
curl -LO "$BASE/qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
curl -LO "$BASE/SHA256SUMS"
sha256sum -c SHA256SUMS
tar -xzf "qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
install -m 0755 qsync /usr/local/bin/qsync
```

发送端和接收端应使用相同版本。v0.9.0 的控制协议仍为 v3（与 v0.3.0 相同），
帧格式未变；包含 checkpoint/meta 优化的版本将 `.meta` 升级为 v2（快照 +
增量日志），旧版本 qsync 会以退出码 9 拒绝 v2，升级或降级前请停止旧传输并
保持两端同版本；降级续传需 `--overwrite` 重新开始或继续使用支持 v2 的版本。
协议和 `.meta` 布局细节见 [实现规格](v0.1-implementation-spec.md) §8.2。
接收端无法写入 `/usr/local/bin` 时，把二进制放到用户目录，并通过
`--remote-bin` 指定绝对路径。

如果使用容器：

```bash
docker build --target runtime -t qsync:dev .
```

- sender 镜像至少包含 `qsync` 和 `openssh-client`；
- receiver 由宿主 sshd 或计算框架的 node-agent 提供，node-agent 镜像中需要有
  `qsync`（或在 SSH 命令中通过绝对路径调用）。

当前仓库的 Dockerfile 中：

- `runtime` 是发送端/生产运行镜像；
- `m5-runtime` 是带 sshd、iperf3、iptables 等的实验镜像，不是生产 receiver
  镜像；
- qsync 仓库不构建 node-agent 镜像。

### 3.2 SSH 免密

发送端必须能非交互登录接收端：

```bash
ssh -o BatchMode=yes user@node01 true
```

qsync 使用 `ssh -o BatchMode=yes -- <target> <command>`，不会提示输入密码。
免密认证、host key、跳板机和端口映射都通过 OpenSSH 自身配置完成。接收端的
host key 必须已经在 `known_hosts` 中，否则 BatchMode 会直接失败；容器中挂载
`~/.ssh` 时，建议预先准备只读的 `known_hosts`。

### 3.3 SSH 端口映射

qsync 没有 `--ssh-port` 参数。容器映射了非 22 端口时，用 `~/.ssh/config`：

```sshconfig
Host node01
  HostName 10.0.0.11
  Port 2222
  User root
  IdentityFile ~/.ssh/qsync_ed25519
```

然后可以使用：

```bash
qsync send /data/source.bin node01:/data/dest.bin
```

目标写成 `user@host:path` 或 `host:path` 均可；`user` 可以和 SSH config 配合。

### 3.4 数据端口

server 默认使用临时端口；生产环境建议指定范围：

```bash
--port-range 41000-41010
```

接收端必须放行该范围。默认 `auto` 在发送端不能用 BBR 时会同时建立 TCP 和
QUIC 监听并做探测，因此建议同一端口段同时放行 TCP 和 UDP；显式
`--protocol tcp` 只需 TCP，显式 `--protocol quic` 只需 UDP。
`--quic-connections N` 要求范围至少包含 N 个 UDP 端口，否则参数错误。
如果经过 NAT 或容器端口映射，还要把该范围映射到 receiver。qsync 不做
NAT 穿透，也不做反向连接；只允许 SSH 可通过时使用下一节的 SSH 数据通道，
需要统一代理出口时使用 3.6 节的 SOCKS5 数据通道。

### 3.5 SSH 数据通道（防火墙/NAT/ProxyJump 兜底）

当 SSH 控制通道可达、但数据端口不能从发送端直连时，可用 `--data-path`：

| 取值 | 行为 |
|---|---|
| `auto`（默认） | TCP 时先直连；若**没有任何一条**直连数据连接建立成功，再回退到 SSH TCP 隧道。QUIC 不隧道 |
| `direct` | 只允许直连，保持旧行为 |
| `ssh` | 强制 TCP 数据面，直接建立 SSH TCP 隧道；不尝试直连，不探测 QUIC |
| `socks5` | 强制 TCP 数据面，所有数据连接经外部 SOCKS5 代理；见 3.6 节 |

```bash
qsync send /data/source.bin node01:/data/dest.bin --data-path ssh
# 固定使用 2 条独立本地 SSH 隧道
qsync send /data/source.bin node01:/data/dest.bin \
  --data-path ssh --ssh-carriers 2
```

- `--data-path ssh`（或 `auto` 回退）使用独立的
  `ssh -N -L 127.0.0.1:<local>:127.0.0.1:<ready.tcp_port>` 进程，复用与
  控制通道相同的 `--ssh`、目标名、现有 sshd 端口和 OpenSSH 配置，不需要
  新增 SSH 服务端监听端口或额外防火墙规则；因此 `~/.ssh/config` 别名和
  `ProxyJump` 跳板机都能工作。
- 接收端 qsync 仍会打开原有数据监听端口，由接收端 sshd 在本机经
  `127.0.0.1:<ready.tcp_port>` 转发访问，发送端网络无需直连该数据端口。
- 需要目标 sshd 允许端口转发（OpenSSH 默认 `AllowTcpForwarding yes`）；
  被禁用或隧道提前退出时会报数据连接错误并提示检查 `AllowTcpForwarding`。
- 默认 `--ssh-carriers auto` 按 `min(3, parallel)` 启动最多 3 条独立
  `ssh -N -L` 隧道，`parallel` 条数据 TCP 流按 `i % N` 轮询分配到各隧道
  （每个隧道都是独立 SSH 进程和 sshd 会话，仍只转发到同一远端数据端口）；
  显式 `--ssh-carriers 1` 保持单隧道行为，显式 N 须 `N <= parallel`，否则
  参数错误。`--data-path direct`/`socks5` 不启动隧道。
- 单隧道时一个隧道进程承载全部 `--parallel` 条 TCP 连接；多隧道时不使用
  额外探测连接，每个真实数据连接计入 `parallel`。隧道内显式禁用压缩；
  隧道模式只支持 TCP，`--protocol quic --data-path ssh` 是参数错误（退出码 2）。
  `auto` 探测并选择 QUIC 后也不会改走 TCP 隧道。
- 隧道启动后做 300 ms 稳定检查，本地端口/隧道启动失败最多重试 3 次并更换
  新本地端口；额外隧道仍失败时降级到已建立隧道（至少保留主隧道）。窗口
  之后或传输中隧道退出不会动态替换或重排数据流，数据连接报错后重跑命令按
  `.part`/`.meta` 续传。
- 直连只有部分连接建立后失败时不会混用直连和隧道，直接报错；重跑命令按
  `.part`/`.meta` 续传。`auto` 直连成功时不会额外启动隧道进程。
- 单隧道吞吐受单个 SSH 连接及其 TCP 流限制，明显低于直连；默认最多 3 条
  固定隧道可缓解单 `sshd` 单核瓶颈，但不能冲击 10GE/50GE 线速，只作为
  可达性保底。隧道内的 TCP 数据由 SSH 加密；直连 TCP 仍是明文，QUIC 仍
  使用 TLS。

#### 3.5.1 接收端发起 SSH 拉取（`qsync receive`）

当只有接收端能 SSH 到源端时，可用 `qsync receive`：

```bash
# 默认：SSH 反向 TCP 隧道（受限网络保底）
qsync receive user@source:/data/source.bin /data/dest.bin \
  --remote-bin /usr/local/bin/qsync

# 直连可达时：源端反向直连接收端（可复用 TCP/QUIC/50GE 参数）
qsync receive user@source:/data/source.bin /data/dest.bin \
  --remote-bin /usr/local/bin/qsync \
  --data-path direct --protocol auto \
  --data-bind 0.0.0.0 --data-host 192.0.2.10 --port-range 41000-41010

# 直连优先，直连不可达时回退 SSH 反向隧道（默认按 parallel 选择最多 3 条承载）
qsync receive user@source:/data/source.bin /data/dest.bin \
  --remote-bin /usr/local/bin/qsync --data-path auto

# 固定使用 2 条独立反向 SSH 承载（各占源端独立 sshd 进程）
qsync receive user@source:/data/source.bin /data/dest.bin \
  --remote-bin /usr/local/bin/qsync --data-path ssh --ssh-carriers 2
```

- `qsync receive` 由接收端主动 SSH 到源端，运行隐藏的 `qsync sender --stdio`；
  控制消息走 SSH stdio，数据走独立帧协议。
  - 默认 `--data-path ssh`：数据经 SSH 的 `-R 127.0.0.1:R:127.0.0.1:L`
    反向转发 TCP，两端只监听 loopback；源端不需要放行 qsync 数据端口，
    也不需要源端访问接收端。默认 `--ssh-carriers auto` 按 `min(3, parallel)`
    启动固定数量的独立反向 SSH 承载：主 SSH 承载控制与承载 1，额外
    `ssh -N -R` 承载各占源端独立 `sshd` 进程；`parallel` 条数据流按
    `i % N` 轮询分配。显式 `--ssh-carriers 1` 保持单隧道行为；显式 N 必须
    `N <= parallel`，否则参数错误。额外承载启动失败会降级到已建立承载
    （至少保留主承载 1）。吞吐仍受 SSH 隧道及单 `sshd` 单核数量限制，
    更高带宽使用 `direct`/`auto` 直连。
  - `--data-path direct`：接收端按 `--data-bind`（默认双栈通配）和
    `--port-range` 监听数据端口，源端 sender 反向直连接收端，支持 TCP/QUIC
    并复用 `qsync send` 的 `flow_balance`、BBR、socket buffer、QUIC 多连接
    等能力；SSH 命令不传 `-R`，不要求源端 sshd 允许 remote forwarding。
    直连 TCP 为明文，QUIC 使用证书 pin；接收端需放行数据端口且源端可达
    接收端地址。
  - `--data-path auto`：按现有 `auto` 语义直连优先，零条直连连接成功才回退
    SSH 反向 TCP 隧道；部分直连成功后失败不混用直连和隧道。直连地址由
    `--data-host` 指定；未设置时源端 sender 取 `SSH_CONNECTION` 中可见的
    接收端源地址（经 `ProxyJump` 时可能看到跳板地址，需显式 `--data-host`）。
  - `--protocol quic` 只走直连，不支持 QUIC over SSH；`--protocol quic` 与
    `--data-path ssh` 是参数错误（退出码 2）。
- 前提：接收端能以密钥方式免密（`BatchMode=yes`）SSH 到源端，可使用
  `~/.ssh/config` 别名和 `ProxyJump`；源端安装包含隐藏 `sender --stdio`
  的同版本 qsync（可用 `--remote-bin` 指定路径）。默认 ssh/auto 回退要求
  源端 sshd 允许 remote TCP forwarding（`AllowTcpForwarding yes`/`remote`，
  若配置了 `PermitListen` 需允许 `127.0.0.1` 上的转发端口）。
- 中断后重跑同一命令按本地 `.part`/`.meta` 续传；本地目标已存在默认拒绝，
  加 `--overwrite` 才覆盖或重置本地残留。`--checkpoint-*`、`--write-mode`、
  `--data-path`、`--data-bind`、`--data-host`、`--port-range`、
  `--ssh-carriers`、`--ssh`、`--remote-bin` 由本地接收端使用；`--parallel`、`--chunk-size`、
  `--inflight-chunks`、`--memory-limit`、`--connect-timeout`、`--bw-limit`、
  `--protocol`、`--quic-*`、`--tcp-socket-buffer` 透传给源端 sender（其中
  `--tcp-socket-buffer` 和 `--quic-*` 同时作用于接收端；`--bw-limit` 需要
  源端安装支持该参数的 qsync）。本地目标路径和覆盖标志始终以本地
  `qsync receive` 参数为准，不使用源端 `FileInfo` 中的占位值。
- 不支持 SOCKS5、常驻 receive、自动重连、`--blake3`；反向 SSH 多承载
  固定上限 3 条（`--ssh-carriers auto|1|2|3`，默认 `auto = min(3, parallel)`，
  `1` 保持单隧道），不做运行时增益扩容/弹性加流；超过约 2.5 Gbps 的
  场景使用 `direct`/`auto` 直连数据面。额外承载启动采用 300 ms 稳定
  检查；承载在启动窗口之后或传输中退出时不会动态替换，数据连接报错后
  重跑同一命令按现有 `.part`/`.meta` 续传。
- 详见 [ssh-data-channel.md](ssh-data-channel.md) §9 与
  [receive-data-path-optimization.md](receive-data-path-optimization.md)。

### 3.6 SOCKS5 数据通道（外部代理）

需要统一代理出口时，可让 TCP 数据连接通过外部 SOCKS5 代理：

```bash
qsync send /data/source.bin node01:/data/dest.bin \
  --data-path socks5 --socks5 127.0.0.1:1080
```

代理需要用户名/密码认证时：

```bash
qsync send /data/source.bin node01:/data/dest.bin \
  --data-path socks5 --socks5 127.0.0.1:1080 \
  --socks5-user alice --socks5-password secret
```

- `--socks5 HOST:PORT`（IPv6 写成 `[addr]:port`）指定外部代理；qsync 不启动
  或回收代理进程。
- `--data-path socks5` 强制 TCP 数据面：不尝试直连、不探测 QUIC、不回退
  SSH 隧道；server 以 `--transport tcp` 启动。`--protocol quic` 与
  `--data-path socks5` 组合是参数错误（退出码 2）。
- 每条 `--parallel` 数据连接都执行一次 SOCKS5 TCP `CONNECT`。目标 host 是
  IP 字面量时发送 IPv4/IPv6 地址；否则作为域名交给代理解析，因此代理必须
  能解析并访问接收端 host 的 `ready.tcp_port`。
- `--socks5-user` 和 `--socks5-password` 必须成对提供，长度 1～255 字节；
  `--socks5` 相关参数只能与 `--data-path socks5` 一起使用。
- `--connect-timeout` 约束单条连接的代理 TCP 建连和 SOCKS5 握手；失败返回
  数据连接错误（退出码 4），错误文本包含 SOCKS 应答描述，认证失败会提示
  对应参数。部分连接建立后失败时重跑命令按 `.part`/`.meta` 续传。
- 性能：SOCKS5 不改变 qsync 帧/校验/checkpoint 开销，但端到端变为“发送端
  →代理→接收端”两段 TCP 加用户态转发。代理在本机时额外延迟较小，但吞吐
  受代理 CPU/线程/拷贝限制；代理在远端时路径更长、不确定性更高。发送端的
  BBR 只作用于非 loopback 的发送端到代理 socket（本机 loopback 代理跳过），
  代理出口的拥塞控制由其自身/宿主机决定；若出口在丢包 WAN 上使用 CUBIC，
  吞吐可能明显下降。该路径定位为可达性/统一代理出口保底，不适合
  100GE/200GE 线速目标。
- 安全：SOCKS5 不加密，发送端到代理的 TCP 数据（含 token 和文件内容）为
  明文；代理不在本机时应使用 VPN/受控隧道或改用加密路径。`--socks5-password`
  会出现在命令行参数中，注意进程可见性。
- 只支持 SOCKS5 TCP `CONNECT`；不支持 `UDP ASSOCIATE`、QUIC/UDP、SOCKS4
  或 HTTP CONNECT。

### 3.7 常驻 server（多次传输，TCP/QUIC）

默认每次 `qsync send` 都会启动一次性 server。若希望由外部程序/控制信道
启动一次 server，再串行服务多次传输，可使用常驻 server：

```bash
# 前台常驻（默认 TCP），由 node-agent / systemd / 容器直接托管
qsync server --control-socket /run/user/$(id -u)/qsync.sock \
  --port-range 41000-41010

# 或通过免密 SSH 一次启动后台常驻进程（setsid 脱离 SSH 会话）
# --transport 支持 tcp|quic|both；QUIC 需要放行 UDP 端口范围
ssh node01 "qsync server --start --control-socket /tmp/qsync.sock \
  --transport both --port-range 41000-41010"

# 发送端复用常驻 server；每次 send 仍经 SSH 控制信道 attach 到该 socket
qsync send /data/source.bin node01:/data/dest.bin \
  --server-socket /tmp/qsync.sock --protocol quic
qsync send /data/other.bin node01:/data/other.bin \
  --server-socket /tmp/qsync.sock --protocol auto

# 通过控制信道停止
ssh node01 "qsync server --stop --control-socket /tmp/qsync.sock"
```

- 常驻 server 支持 `--transport tcp|quic|both`，默认 `tcp`；会话串行，
  同一时间只处理一个传输。第二个并发 `send` 会立即收到 busy 错误（退出码 4），
  应在第一个传输完成并释放会话后重试。
- TCP 会话按启动参数 `--port-range` 绑定 TCP listener；QUIC 会话为每个会话
  绑定 `--quic-connections` 个 UDP socket、生成新证书和 token，并通过 `ready`
  下发端口与证书指纹；`both` 同时提供 TCP 和 QUIC，供客户端选择。会话结束会
  关闭并释放本会话的 listener、QUIC endpoint 和 runtime，同一端口范围可立即
  被下一次会话复用。
- QUIC 数据面只走直连 UDP：`--protocol quic` 不能与 `--data-path ssh`/
  `socks5` 组合；`--data-path ssh`/`socks5` 配合 `--protocol auto` 时强制
  TCP。只用 TCP 时不需要放行 UDP；使用 `both`/`quic` 时需放行 UDP
  `--port-range`。SSH 只承载控制面，QUIC 数据不经过 SSH。
- 控制入口仅为本机 Unix socket（权限 0600），不新增用户名/密码/token 鉴权；
  依赖 SSH 与本机用户权限隔离，node-agent 和 SSH 用户应使用同一 UID。不要把
  socket 放到其他用户可写的目录。数据面使用每会话随机 token 的 `AUTH`。
- server 侧参数以常驻进程启动时为准；`qsync send --server-socket` 传入非默认的
  `--port-range`、`--quic-connections`、`--checkpoint-bytes`、
  `--checkpoint-interval`、`--idle-timeout` 或 `--write-mode` 会报配置错误
  （退出码 2）。
  `--parallel`、`--chunk-size`、`--overwrite`、`--blake3`、`--protocol` 以及
  `--quic-udp-buffer`（发送端 UDP 缓冲预算）仍按会话生效；QUIC 连接数由
  server 启动参数决定，`--parallel` 必须不少于该连接数。
  `--tcp-socket-buffer` 在常驻模式下分两侧生效：启动 server 时用
  `server --tcp-socket-buffer SIZE` 固定接收侧 TCP listener/accepted
  socket 的 buffer，`send --server-socket --tcp-socket-buffer SIZE` 配置
  发送端 socket；需要两端同时生效时分别在 server 启动和 send 时指定。
  接收端写模式同理，需要在 `server --start ... --write-mode direct` 启动时
  固定；`send --server-socket` 不能携带非默认 `--write-mode`。
- `--protocol` 行为：服务端仅提供 TCP 时用 TCP（显式 `quic` 报错）；仅提供
  QUIC 时用 QUIC（显式 `tcp` 报错）；`both` 下显式 `tcp`/`quic` 按指定传输，
  `auto` 在发送端本机可用 BBR 时直接选 TCP，不可用 BBR 时沿用 QUIC 握手
  RTT/丢包探测并回退 TCP。
- 每个会话生成新 token 和独立数据面；续传继续使用 `.part`/`.meta` 和 bitmap。
- 会话级错误只结束当前传输，server 继续服务下一个会话。客户端断开/控制通道
  EOF 会取消当前会话，`--stop` 会取消活动会话并等待清理完成。
- `--stop` 停止接收新会话，取消当前活动会话（若有），清理 socket 后退出；
  被中断的传输保留 `.part`/`.meta`，重跑可续传。外部也可以直接结束前台进程；
  残留 socket 会在下一次 `--control-socket`/`--start` 时自动清理（路径不是
  socket 时拒绝删除）。`--start` 的后台进程日志被丢弃，需要日志时请用前台
  托管方式。
- 设计与边界见 [persistent-server.md](persistent-server.md)。

### 3.8 目标路径

目标是**文件路径**，不能是目录或以 `/` 结尾。目标父目录必须存在且可写，
qsync 不自动创建目录。目标、`.qsync.part`、`.qsync.meta` 不能是符号链接。

### 3.9 IPv6

数据监听是双栈的，IPv4 和 IPv6 使用同一端口。IPv6 字面量必须加方括号：

```bash
qsync send /data/source.bin user@[2001:db8::10]:/data/dest.bin
```

方括号用于区分地址中的冒号和 `host:path` 分隔符。接收端防火墙需要同时放行
该数据端口的 IPv6 流量（`ip6tables` 或 `nft` 的 `inet` 表）。IPv6 双栈已在
loopback 自动化测试中验证；跨机 IPv6 路径尚未实测。

## 4. 快速开始

### 4.1 容器发送（推荐）

在 sender 容器中挂载源文件和 SSH 配置：

```bash
docker run --rm \
  -v "$PWD:/data:ro" \
  -v "$HOME/.ssh:/root/.ssh:ro" \
  qsync:dev send /data/source.bin user@node01:/data/dest.bin \
  --remote-bin /usr/local/bin/qsync \
  --port-range 41000-41010
```

前提：

- sender 容器能解析并访问 `node01`；
- `node01` 的 SSH 端点允许执行
  `/usr/local/bin/qsync server --stdio`；
- `41000-41010` 从 sender 可达；若只允许 SSH，使用 `--data-path ssh`
  （需 sshd 允许 TCP 转发）；若必须经统一出口代理，使用 3.6 节的
  `--data-path socks5`。

如果 receiver 是同一 Docker network 中的 node-agent 容器，可以直接使用
服务名；如果 SSH 端口映射到宿主机，使用 `~/.ssh/config` 的 `Host/Port`。

### 4.2 宿主机二进制（兜底）

```bash
qsync send /data/source.bin user@node01:/data/dest.bin \
  --parallel 8 --chunk-size 16MiB --port-range 41000-41010
```

首次使用建议先用 1 GiB 文件验证 SSH、端口段和权限，再跑 10 GiB。

### 4.3 接收端

接收端不需要手工启动 qsync server。`qsync send` 会通过 SSH 执行：

```text
qsync server --stdio
```

server 只服务本次传输，完成后退出。计算框架只需要保证：

1. SSH 端点可登录；
2. `qsync` 可执行（或在 `--remote-bin` 指定路径）；
3. 目标目录可写；
4. 数据端口段从 sender 可达；仅使用 SSH 隧道时需允许 TCP 端口转发，
   使用 SOCKS5 时需代理可达接收端数据端口。

### 4.4 进度输出

传输期间 `qsync send` 每秒在 stderr 刷新一行进度：百分比、已传/总大小、速率
和 ETA：

```text
qsync:  42.3% 4.23/10.00 GiB  102.4 MiB/s ETA 0m58s
```

stderr 不是终端（写入日志或由编排系统捕获）时，改为每 10 秒或每跨过 10%
输出一行，避免刷屏。传输结束后打印最终统计：

```text
qsync: sent 10737418240 bytes in 105.612s (96.9 MiB/s), 640 chunks, 0 resumed
```

进度行只影响显示，不改变协议或重试行为；自动化脚本应解析最终统计行。

### 4.5 BLAKE3 摘要

`--blake3` 在传输过程中计算源文件的 BLAKE3-256，不需要传输结束后再读一遍
文件。成功后向 stdout 输出一行，格式与 `b3sum` 相同：

```text
$ qsync send /data/source.bin user@node01:/data/dest.bin --blake3
3c559804cd9d0c476fcb9bccbbb0e347f1cecba2d0406d4a6579499818d5527f  /data/source.bin
```

接收端用 `b3sum /data/dest.bin` 校验同一值即可。进度行和最终统计仍写到
stderr，stdout 只有摘要行。

限制：

- 要求 `--chunk-size` 是 2 的幂（4/8/16/32/64 MiB；默认 TCP 16 MiB、
  QUIC 8 MiB），否则退出码 2。
- 发送端每个 chunk 会多算一次 BLAKE3；BLAKE3 吞吐远高于数据面带宽，实测未
  观察到明显退化。
- 续传时已提交的 chunk 不重传，但会由后台线程读取并计入摘要；摘要始终覆盖
  整个文件。
- BLAKE3 不是 SHA-256，应用层需要用 `b3sum` 或 BLAKE3 库校验。

## 5. 多次传输与并发

- **顺序多次 send**：每次启动新的 server，互不影响；也可用 3.7 节的常驻
  server（TCP/QUIC）复用同一个进程串行传输。
- **不同目标并发**：可以并行；每个 server 使用自己的 token 和数据端口，
  需要足够的端口范围和系统资源。常驻 server 本身是串行的，并发传输请使用
  多个一次性 server 或多个常驻实例。
- **同一目标并发**：会争用 `.qsync.part`/`.qsync.meta`，不要这样做；请串行，
  或改用不同目标路径。`--overwrite` 不是并发锁。
- 默认仍是一次性 server 模型。常驻模式为可选能力，支持 TCP/QUIC 和串行
  会话；并发的第二个 attach 会立即返回 busy 错误而不排队。

## 6. 断点续传

重跑同一条命令即可续传：

```bash
qsync send /data/source.bin user@node01:/data/dest.bin \
  --port-range 41000-41010
```

- 目标同目录会保留 `<dest>.qsync.part` 和 `<dest>.qsync.meta`。
- 已提交的 chunk 会跳过；只重传未提交部分。
- v2 `.meta` 是单文件：v2 快照 + append-only `QSNJ` 增量日志；常规 checkpoint
  只追加本次提交的 chunk 哈希记录，日志累计超过阈值后才原子压缩为新的快照，
  不产生额外 sidecar 文件。
- 若崩溃留下未完成的日志尾部，续传会自动截断到最后一个有效记录；中间记录
  损坏、校验失败或版本/序号冲突会报错（退出码 9）。确认旧状态可以放弃时，
  加 `--overwrite` 重新开始。
- 进行中的旧 v1 `.meta` 会在续传准备阶段原子迁移为 v2 并保留已完成进度；
  已完成的 v1 直接按完成路径清理。旧版本 qsync 读到 v2 会报不兼容，
  降级续传需 `--overwrite`。
- `.meta` 不匹配源身份、文件大小、chunk 大小或校验失败时，默认报错。
- 传输成功后 `.part` 和 `.meta` 会自动清理；不要手工删除正在续传的状态。

源文件身份使用 size、mtime、inode 和 device 校验。传输过程中源文件被修改会
以退出码 7 中止。

## 7. 防火墙与 NAT

需要放行两类流量：

1. SSH 端口（通常 22，或容器映射端口）；
2. qsync 数据端口段，例如 `41000-41010`。默认 `auto` 可能使用 TCP 或
   QUIC，建议同一范围同时放行 TCP 和 UDP；显式 `--protocol tcp` 只需
   TCP，显式 `--protocol quic` 只需 UDP。

NAT/容器场景：

- DNAT/端口映射必须覆盖数据端口段；`auto`/`both` 和 QUIC 还需放行 UDP；
- 只映射 SSH 端口时，直连模式的数据连接会失败；可显式使用
  `--data-path ssh`，或保留默认 `auto` 在直连失败后回退 SSH TCP 隧道；
  若存在统一出口 SOCKS5 代理，可使用 `--data-path socks5 --socks5 ...`；
- node-agent 不应自定义代理数据面；默认数据连接直连 qsync server，
  `--data-path ssh` 仅使用 sshd/OpenSSH 的 TCP 端口转发，
  `--data-path socks5` 只使用外部 SOCKS5 代理的 TCP `CONNECT`；
- 云安全组、物理防火墙和容器网络策略都要放行该范围。

qsync 不会自动穿透 NAT、不会打洞、不会建立反向连接。仅 SSH 可达时可使用
`--data-path ssh`（需要目标 sshd 允许 `AllowTcpForwarding`）；需要统一
代理出口时可使用 `--data-path socks5`（代理需能访问接收端数据端口，且
SOCKS5 不加密）；其他不可信网络应使用 VPN 或受控隧道承载整个连接，而不是
只加密 SSH 控制面。

## 8. 退出码与故障排查

| 退出码 | 含义 | 常见处理 |
|---:|---|---|
| 0 | 成功 | 校验目标 SHA-256、确认无 sidecar 残留 |
| 2 | 参数/用法错误 | 检查 `--parallel`、`--chunk-size`、`--port-range`、`--data-path`、`--socks5*`、`--server-socket` |
| 3 | SSH/启动失败 | 检查 `ssh -o BatchMode=yes host true`、key、`--remote-bin` |
| 4 | 数据连接失败/中断 | 检查数据端口段、防火墙/NAT、端口范围；SSH 隧道模式检查 `AllowTcpForwarding`；SOCKS5 模式检查代理地址、认证和代理到数据端口的可达性 |
| 5 | 目标/文件系统/权限/空间 | 检查目标是否存在、父目录权限、磁盘空间 |
| 6 | 校验/协议错误 | 重跑；持续出现时保留日志和 meta |
| 7 | 源文件变化 | 确保源文件稳定后重跑 |
| 8 | 磁盘空间不足 | 扩容或清理目标文件系统 |
| 9 | 协议/meta 不兼容 | 确认版本；必要时人工清理或 `--overwrite` |
| 10 | 内部错误 | 保留 stderr 日志和现场，提交问题 |
| 130 | Ctrl-C | 重跑即可续传 |

常见问题：

- **SSH 成功但数据连接失败**：通常是数据端口段未放行，或 NAT 只映射了 SSH。
  可用 `--data-path ssh` 显式走 SSH TCP 隧道（或默认 `auto` 自动回退）；
  若提示 `AllowTcpForwarding`，检查目标 sshd 是否禁用端口转发。若使用
  `--data-path socks5`，检查 SOCKS5 代理是否可达、认证参数是否正确，以及
  代理能否连接接收端的 `ready.tcp_port`。
- **`qsync: remote qsync exited with ...`**：远端 `qsync` 不存在、不可执行，
  或 `--remote-bin` 路径错误。
- **目标已存在**：默认不覆盖；确认后加 `--overwrite`。
- **meta 不匹配**：源文件或参数变了；确认可放弃旧状态后再 `--overwrite`。
- **进度只显示 MiB**：v0.1 的进度输出较简单；不影响传输正确性。

## 9. 性能与调参

默认值适合大多数 10 GE 以内场景：

- `--parallel 8`
- `--chunk-size`：TCP 默认 16 MiB，QUIC 默认 8 MiB
- `--inflight-chunks`：TCP 默认 2，QUIC 默认 1
- `--checkpoint-bytes 16MiB`、`--checkpoint-interval 100ms`
- `--connect-timeout 10s`、`--idle-timeout 60s`

chunk 和 inflight 的默认值随数据面 transport 变化，只有用户没有显式传参时
才按 transport 取值。QUIC 的 8 MiB chunk 与 8 MiB stream window 对齐，
inflight 1 避免每个 stream 堆积未提交 chunk；10 GiB WAN（100 ms/0.1%）
实测 103.3 MiB/s，为 TCP+BBR 的 93.9%，详见
[M9 Q5 报告](../experiments/reports/m9-q5.md)。显式传入的
`--chunk-size`/`--inflight-chunks` 始终优先。

QUIC 的 UDP 缓冲是总预算：`--quic-udp-buffer` 默认 64 MiB，按
`--quic-connections` 均分，每 socket 至少 4 MiB。N=1 时与旧版的 64 MiB
单 socket 请求等价。内核会把每个请求翻倍，因此要真正生效，两端需要把
上限提高到至少总预算的两倍，推荐 256 MiB：

```bash
sysctl -w net.core.rmem_max=268435456 net.core.wmem_max=268435456
```

10GE LAN、p8、10 GiB 单连接实测：默认 32 MiB 上限时约 205 MiB/s，且每
10 GiB 有约 82 万 `RcvbufErrors`；提高上限并启用零拷贝写路径后为
227 MiB/s，丢包为 0。未提高上限时 qsync 只记录告警，行为与旧版一致，
不会回退。

TCP 数据 socket 默认由内核自动调优，qsync 不修改系统 `tcp_wmem`/`tcp_rmem`。
在 RTT 较高的路径上，如果 OS 自动调优上限小于每连接 BDP，窗口可能成为吞吐
瓶颈；可显式传入 `--tcp-socket-buffer SIZE`（例如 `32MiB`）为每条 TCP 数据
socket 请求 `SO_SNDBUF`/`SO_RCVBUF`。该值是每 socket 请求，内核通常翻倍并
受两端 `net.core.rmem_max`/`net.core.wmem_max` 限制；要让请求完整生效，
两端 sysctl 上限应不低于请求值。qsync 在 `--verbose` 下记录实际生效值，被
截断或设置失败时告警，不会自动修改 sysctl。未指定该参数时保持 OS 自动调优。
一次性 server 由 `send` 通过远端命令透传；常驻 server 的接收侧在启动时固定
（`server --start ... --tcp-socket-buffer SIZE`），发送端在 `send
--server-socket ... --tcp-socket-buffer SIZE` 指定，需要两端生效时分别指定。
该选项只影响 TCP 数据 socket，对 QUIC 无影响；它也不计入 `--memory-limit`
的进程内存预算，内核 socket 缓冲上限约为每连接 4×SIZE（双向、内核翻倍），
应按 `--parallel` 和可用内存评估。

接收端写路径默认 `--write-mode buffered`（通过文件系统页缓存的 `pwrite`）。
目标为本地 NVMe/XFS/ext4 等高速存储且多 worker 并发写同一目标文件时，可显式
指定 `--write-mode direct`：接收端对 `.part` 另开 `O_DIRECT` fd，对 4096 字节
对齐的帧执行对齐直接写，每 worker 增加 1 MiB 对齐缓冲（计入
`--memory-limit` 检查）。该模式只在 `parallel > 1`、多 chunk 的传输中尝试；
单 worker、单 chunk、非 4096 对齐尾块以及不支持 `O_DIRECT` 的文件系统
（例如 tmpfs）自动回退 buffered，运行中遇到 `EINVAL`/`EOPNOTSUPP`/`ENOSYS`
也会降级并用 buffered 重试当前帧，不改变 `.part`/`.meta` 格式、checkpoint
或续传语义。`--verbose` 会记录请求与实际生效的写模式；请求 `direct` 但最终
回退 buffered 时会告警。默认保持 buffered，慢盘/网络文件系统请先自行验证。
一次性 server 由 `send --write-mode direct` 透传（例如
`qsync send /data/src.bin host:/data/dst.bin --write-mode direct`）；常驻
server 在启动时用 `server --start ... --write-mode direct` 固定，之后正常
`send --server-socket` 复用（见 3.7 节）。在独立 NVMe 节点 8 GiB loopback
验证中，XFS 的 P4–P16 接收吞吐相对 buffered 提升约 2.3–2.5 倍、ext4 约
1.8–2.1 倍且接收端 sys CPU 大幅下降；tmpfs 自动回退后与 buffered 持平。
完整结果见 [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.19。

checkpoint 默认 16 MiB/100 ms。meta v2 的常规提交只追加本次 pending chunk
的增量日志（`64 + 40 × N` 字节），不再重写完整 `.meta`，因此大文件和高带宽
场景不再需要为了 meta 写放大而调大 checkpoint；`--checkpoint-bytes` 和
`--checkpoint-interval` 仍决定 `.part` `fdatasync` 频率、`ACK_COMMIT` 等待
和失败重传窗口。`idle_workers` 触发带 5 ms 连续空闲宽限期，chunk 间隙不会
提前提交。更频繁的提交会缩短 `ACK_COMMIT` 等待；QUIC 多 stream 下如果间隔
放大到秒级，接收端会等到 8 个 worker 同时空闲才提交，吞吐明显下降。TCP 和
磁盘目标已实测无回退，见 [M9 Q5 报告](../experiments/reports/m9-q5.md)。

`--data-path ssh` 和 `--data-path socks5` 是非直连可达性路径，不应作为
高吞吐默认值：SSH 隧道受固定最多 3 条 SSH 连接/`sshd` 单核和 SSH 加密
吞吐限制；SOCKS5 受代理用户态转发和其出站 TCP 拥塞控制限制。使用 SOCKS5 时，发送端 `auto` 的 BBR
只作用于发送端到代理的 socket，WAN 段由代理出口决定；代理本机/出口的
拥塞控制和缓冲需要单独验证。

25GE/40GE/100GE 不能只调大 `--checkpoint-interval`。两个阈值谁先到谁触发：
10GE TCP 下 16 MiB 约每 15 ms 就触发一次，100 ms 上限根本不会生效；链路
越快，16 MiB 触发越频繁。高速链路应优先提高 `--checkpoint-bytes`，再按
`fdatasync` 延迟和崩溃恢复重复量微调：

| 链路 | 起始 `--checkpoint-bytes` | `--checkpoint-interval` |
|---|---:|---:|
| 10GE | 16 MiB | 100 ms |
| 25GE | 64 MiB | 100 ms |
| 40GE | 128 MiB | 100 ms |
| 100GE | 512 MiB–1 GiB | 100 ms |

这些只是起点，必须用目标磁盘/NVMe 的 `fdatasync` 延迟和实际吞吐验证。
100GE 下每 chunk 持久化后再 `ACK_COMMIT` 的模型本身可能成为瓶颈，需要
批量提交、解耦“已接收/已持久化”两级 ACK 或多连接，单改默认值不够。
另外单条 QUIC 连接在当前 CPU 上约 220 MiB/s（10GE LAN），25GE 以上 LAN
应继续用 TCP 多连接；`auto` 在 BBR 可用时本来就会选 TCP。显式 QUIC 可用
`--quic-connections N` 把用户态包处理分到 N 条连接。D3 产品路径 1 GiB
10GE LAN 中，新内核接收端 N=1/2/4/8 约为 222/382/654/922 MiB/s，
10 GiB N=8 约 1076 MiB/s；CentOS 7（3.10）接收端约
212/333/464/519 MiB/s，10 GiB N=8 约 537 MiB/s，N=8 加
`--inflight-chunks 4` 约 588 MiB/s。接收端内核决定 LAN N=8 的上限；
N=16 没有继续提升。老内核 1 Gbps WAN 的 1 GiB N=2–4 保持链路速率，
单连接 CPU 从约 75% 降到 50%/35%；10 GiB 建议用 N=2（N=4 约为 N=1
的 95%）。默认仍是 1 连接，`auto` 不会自动调 N。

Linux bond/LACP 多链路场景下，直连 TCP 且 `--parallel > 1` 时 qsync 会
自动检测发送端出口 bond 和 `xmit_hash_policy`：对 `layer3+4`/`encap3+4`
（及未知策略）用候选源端口探测 slave 分布并尽量均分连接；`layer2+3`/
`layer2` 等源端口不参与哈希的策略检测后回退普通连接。该机制不自动配置
或绑定额外源 IP，也不修改 bond 或交换机配置。它依赖读取
`/sys/class/net/<iface>/bonding/` 和 `/proc/net/dev`；非 Linux、无多 slave
bond、单连接、上述文件不可读或探测失败时透明回退。实际分流仍受交换机 LAG
哈希配置约束，无需新增 CLI 参数。

参考结果：

- 物理 10GE、tmpfs 目标：约 1119 MiB/s，接近线速；
- 物理 10GE、`/data` 磁盘目标：约 750 MiB/s，受目标磁盘限制；
- 容器 tmpfs：约 2.17 GiB/s；
- 容器 10 GiB 磁盘：约 740 MiB/s。

不要在没有 profiling 的情况下改默认值。`--parallel` 增大不一定更快；目标磁盘
或 CPU 可能先成为瓶颈。`--memory-limit` 是预算上限，不是缓存大小；实际内存
主要由 `--parallel` 决定。

高延时 WAN（RTT 50 ms 以上、有随机丢包）：

- 优先使用 TCP+BBR：发送端内核 >= 4.9 并启用 BBR；Rocky Linux 9+ 默认
  满足。CentOS 7（3.10）没有 BBR，elrepo 也已停止为 el7 构建新内核；
  这类发送端由默认 `auto` 选 QUIC，不依赖内核 BBR。
- 启用方式：

  ```bash
  sysctl -w net.ipv4.tcp_congestion_control=bbr
  # 持久化：写入 /etc/sysctl.d/90-qsync-bbr.conf
  ```

- 实测（1 Gbps、100 ms RTT、0.1% 丢包、10 GiB）：BBR 105.6 MiB/s，CUBIC
  只有 7.4 MiB/s；1% 丢包下差距更大。多流并行无法弥补 CUBIC 的丢包退化。
  见 [M7 报告](../experiments/reports/m7-wan.md)。
- TCP 数据面不加密；WAN 不可信网络需要加密时，用 WireGuard 或 SSH 隧道
  承载，或显式使用 `--protocol quic`（QUIC 数据面自带 TLS）。
- LAN 场景继续使用 TCP 多流：TCP+BBR 已接近链路上限。M8 评估结论：仅当
  发送端无法启用内核 BBR 且实测 CUBIC 塌陷时，才考虑用户态 QUIC；目标
  平台（Rocky Linux 9+）继续 TCP+BBR。
- 默认 `--protocol auto`：发送端能用 BBR 时启动 `server --transport tcp`，
  走 TCP+BBR 并只在数据 socket 上设置 BBR（不修改系统 sysctl）；不能设置
  BBR 时启动 `both`，先做一次 QUIC 握手，RTT ≥ 10 ms 或握手有丢包则走
  QUIC，低 RTT 且无丢包则走 TCP。UDP 被挡或握手超时会回退 TCP。
- 低 RTT 但高丢包的路径可能被 `auto` 判成 TCP；这种场景用
  `--protocol quic` 强制 QUIC。证书指纹错误/TLS alert 不会回退，传输直接
  失败。
- 高 BDP 路径（例如数十 Gbps 链路配合 100–200 ms RTT）下，默认窗口/连接数
  往往先于链路成为瓶颈；可以显式调优（默认值不变，`auto` 不会自动启用）：
  - TCP+BBR：两端设置 `--tcp-socket-buffer 32MiB`，并按路径尝试
    `--parallel 16`（常驻 server 需在 `server --start` 时同时指定
    `--tcp-socket-buffer 32MiB`，发送端在 `send --server-socket` 指定；
    一次性 server 由 `send` 透传）。在 50GE 仿真的 100/200 ms ×
    0.01%/0.1%/1% 六个条件、32 GiB 下，`parallel=16` +
    `tcp-socket-buffer=32MiB` 为 884.7–2643.9 MiB/s，较默认 TCP P8
    提升约 12.5–16.4×；相同条件下 P16 高于 P32。`--parallel` 和
    socket buffer 会按连接放大内存/内核缓冲，需结合可用内存和
    `rmem_max`/`wmem_max` 设置。
  - QUIC：一次性路径可用 `--quic-connections 8 --parallel 32
    --inflight-chunks 2`；常驻 server 需在启动时指定
    `--quic-connections 8`，发送端指定 `--parallel 32
    --inflight-chunks 2`（UDP buffer 保持默认 64 MiB；提高到 128 MiB
    只消除接收缓冲错误，在这组条件下无吞吐收益）。同六个条件、32 GiB
    下为 578.4–1358.7 MiB/s，较默认 QUIC N1 提升约 5.3–7.7×，但仍比
    调优后的 TCP+BBR 慢约 1.5–1.9×；发送端可用 BBR 时优先 TCP，QUIC
    用于无 BBR 发送端或明确需要 UDP/QUIC 的场景。进一步放大 QUIC
    流控窗口到每连接 64/128 MiB 也无吞吐收益（16 GiB 小验证约 -9%，
    且内存与 UDP 接收缓冲错误增加），因此未提供窗口参数，保持默认
    32 MiB 连接窗口/8 MiB stream 窗口。
  - 这些显式参数只用于高 BDP 路径；低 RTT/LAN 继续保持默认，避免把特定
    链路参数写死到默认路径。测量环境和完整矩阵见
    [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.17–§7.18。

## 10. 命令行参数

### `qsync send`

```text
qsync send <source> <user@host:path> [options]
```

| 参数 | 说明 | 默认/范围 |
|---|---|---|
| `--parallel N` | 并行连接数；QUIC 下为 stream 数 | 8，1～32 |
| `--chunk-size SIZE` | chunk 大小 | TCP 16 MiB / QUIC 8 MiB，4～64 MiB，1 MiB 对齐 |
| `--memory-limit auto\|SIZE` | 内存预算上限 | auto；auto 为 `min(MemAvailable×20%, 1 GiB)` |
| `--checkpoint-bytes SIZE` | 接收端 checkpoint 字节阈值 | 16 MiB |
| `--checkpoint-interval DURATION` | checkpoint 时间间隔 | 100 ms |
| `--inflight-chunks N` | 每 worker 未 commit chunk 上限 | TCP 2 / QUIC 1，1～8 |
| `--connect-timeout DURATION` | TCP connect / SSH 隧道本地连接 / SOCKS5 建连与握手 / QUIC 握手超时 | 10 s |
| `--idle-timeout DURATION` | 接收端无有效帧超时 | 60 s |
| `--bw-limit SIZE` | 发送端聚合数据速率上限（字节/秒），如 `100m`、`500k`；不设置表示不限速 | 未设置 |
| `--port-range A-B` | 数据端口范围；QUIC 至少包含 N 个端口 | 临时端口 |
| `--quic-connections N` | 独立 QUIC 连接数；要求 N ≤ `--parallel` | 1，1～16 |
| `--quic-udp-buffer SIZE` | QUIC UDP 缓冲总预算，按连接均分 | 64 MiB |
| `--tcp-socket-buffer SIZE` | 每 TCP 数据 socket 的 `SO_SNDBUF`/`SO_RCVBUF` 请求；仅显式指定时生效，未设置由 OS 自动调优；受 `net.core.rmem_max`/`wmem_max` 限制 | 未设置 |
| `--write-mode buffered\|direct` | 接收端写路径；`direct` 尝试对齐 `O_DIRECT`，不支持的 FS/非对齐尾块/单 worker 自动回退 buffered；常驻 server 需启动时指定 | buffered |
| `--ssh PATH` | SSH 可执行文件 | `ssh` |
| `--remote-bin PATH` | 远端 qsync 路径 | `qsync` |
| `--server-socket PATH` | 远端常驻 qsync server 的控制 socket；经 SSH `server --attach` 控制，支持 TCP/QUIC；服务端传输由启动参数决定 | 无 |
| `--overwrite` | 覆盖目标或重建残留状态 | false |
| `--blake3` | 传输中计算源文件 BLAKE3-256，成功后输出 b3sum 兼容行 | false |
| `--encrypt off` | v0.1 仅支持 off | off |
| `--protocol auto\|tcp\|quic` | 数据面传输；`auto` 按本机 BBR 和 QUIC 探测选择 | auto |
| `--data-path auto\|direct\|ssh\|socks5` | 数据通道路径；`auto` 直连优先、零连接成功才回退 SSH TCP 隧道；`ssh` 强制隧道；`socks5` 强制外部 SOCKS5 TCP 代理；`ssh`/`socks5` 只支持 TCP | auto |
| `--ssh-carriers auto\|1\|2\|3` | SSH 数据隧道数：`auto` 取 `min(3, parallel)`；显式 N 须 `N <= parallel`；仅 `--data-path ssh` 和 `auto` 回退生效，direct/socks5 不建隧道；`1` 保持单隧道 | auto |
| `--socks5 HOST:PORT` | 外部 SOCKS5 代理地址；仅配合 `--data-path socks5`，IPv6 写成 `[addr]:port` | 无 |
| `--socks5-user USER` | SOCKS5 用户名（RFC 1929）；与 `--socks5-password` 成对 | 无 |
| `--socks5-password PASSWORD` | SOCKS5 密码（RFC 1929）；与 `--socks5-user` 成对 | 无 |
| `--verbose` | 详细日志到 stderr | false |

`SIZE` 支持 `KiB`/`MiB`/`GiB`/`KB`/`MB`/`GB` 等后缀；`DURATION` 支持
`500ms`、`2s`、`1m`、`1h` 等写法。`--help` 和 `--version` 由 clap 提供。
`auto` 的选择日志会输出 RTT、握手丢包数和最终 transport；低 RTT 误判时用
`--protocol quic` 覆盖。`--data-path ssh` 与 `--protocol quic` 组合是参数错误；
`--protocol quic`（或 `auto` 最终选择 QUIC）不会回退到 SSH TCP 隧道。
`--data-path socks5` 要求 `--socks5`，强制 TCP、不探测 QUIC；
`--protocol quic --data-path socks5` 是参数错误；`--socks5` 相关参数只能
与 `--data-path socks5` 一起使用。`--ssh-carriers` 默认 `auto` 在
`--data-path ssh`/`auto` 回退时按 `min(3, parallel)` 启动最多 3 条独立
`ssh -N -L` 隧道，`parallel` 条流按 `i % N` 轮询；显式 `--ssh-carriers 1`
保持单隧道行为，显式 N 须 `N <= parallel`。`--server-socket` 复用远端常驻 server，
支持 `--protocol tcp|quic|auto`；非默认 server 侧参数（含
`--quic-connections`、`--write-mode direct`）不能与它一起使用，实际传输以
`ready` 中服务端提供的能力为准（见 3.7 节）。
`--connect-timeout` 同时控制直连、SSH 隧道本地连接以及 SOCKS5 连接+握手的
单次尝试超时。
`--bw-limit` 限制的是发送端应用层数据速率，作用于所有连接/stream 的聚合
总量，覆盖 TCP、QUIC、直连、`--data-path ssh`、SOCKS5、`auto` 和
`--server-socket`；`SIZE` 为每秒字节数，支持 `100m`（100 MiB/s）、`500k`
（500 KiB/s）这样的写法（`k`/`m`/`g` 按 1024 进制）。它不包含 56 B 帧头、
TCP/IP/UDP/QUIC/SSH/SOCKS5 封装和重传，因此实际链路占用略高于设定值；
1 MiB 帧粒度意味着低速时存在整帧突发。接收端按完整有效帧刷新 idle
timeout，QUIC 连接也使用同一 `--idle-timeout` 作为连接空闲超时；若
`1 MiB / --bw-limit` 不小于 `--idle-timeout`（默认 60 s，约对应
17.1 KiB/s 及以下，接近时留余量）需同时调大 `--idle-timeout`。
`--server-socket` 不能在 `send` 上传非默认 `--idle-timeout`，低速时需在
常驻 server 启动时指定更大的值。`qsync server` 不接受 `--bw-limit`；
`--server-socket` 时限速在发送端本地生效。`--bw-limit` 不写入 `.meta`，
续传时可以直接修改速率而无需 `--overwrite`。
`--tcp-socket-buffer` 是每 socket 的 TCP 发送/接收缓冲请求，只在显式传入时
调用 `setsockopt(SO_SNDBUF/SO_RCVBUF)`；不传时保持系统自动调优。一次性
server 由 `send` 通过远端命令透传，常驻 server 的接收侧需在 server 启动时
指定（见 3.7 节）；`send --tcp-socket-buffer` 只配置发送端 socket。内核通常
把请求翻倍并受 `net.core.rmem_max`/`net.core.wmem_max` 限制；完整生效需要
两端 sysctl 上限不低于请求值。`--verbose` 会记录实际生效值，被内核截断或设置
失败时 qsync 记录告警但不修改 sysctl；该选项只影响 TCP 数据 socket，不影响
QUIC，也不计入 `--memory-limit` 的进程内存预算（每连接缓冲内存随
`--parallel` 和该值增长，按可用内存设置）。

### `qsync receive`

```text
qsync receive <user@host:/path/file> <local-dest> [options]
```

| 参数 | 说明 | 默认/范围 |
|---|---|---|
| `--overwrite` | 覆盖本地目标或重建本地残留状态 | false |
| `--parallel N` | 数据连接数，传给源端 sender | 8，1～32 |
| `--chunk-size SIZE` | chunk 大小，传给源端 sender | 16 MiB，4～64 MiB，1 MiB 对齐 |
| `--memory-limit auto\|SIZE` | 源端发送内存预算 | auto |
| `--checkpoint-bytes SIZE` | 本地接收端 checkpoint 字节阈值 | 16 MiB |
| `--checkpoint-interval DURATION` | 本地接收端 checkpoint 时间间隔 | 100 ms |
| `--inflight-chunks N` | 源端每 worker 未 commit chunk 上限 | 2，1～8 |
| `--connect-timeout DURATION` | 源端连接反向转发端口/接收端直连地址的超时 | 10 s |
| `--idle-timeout DURATION` | 本地接收端无有效帧超时；非默认值同时作为远端 sender QUIC 空闲超时 | 60 s |
| `--bw-limit SIZE` | 源端发送端聚合数据速率上限（字节/秒），如 `100m`、`500k`；传给源端 sender | 未设置 |
| `--write-mode buffered\|direct` | 本地接收端写路径 | buffered |
| `--data-path ssh\|direct\|auto` | 数据路径：ssh（反向 SSH TCP，默认）、direct（源端直连接收端）、auto（直连优先，零直连成功回退 ssh） | ssh |
| `--protocol auto\|tcp\|quic` | 数据面传输；QUIC 只走直连，与 ssh 路径互斥 | auto |
| `--quic-connections N` | 直连 QUIC 连接数（本地接收端与源端共用） | 1，1～16；不超过 `--parallel` |
| `--quic-udp-buffer SIZE` | QUIC UDP 缓冲总预算 | 64 MiB |
| `--tcp-socket-buffer SIZE` | 接收端 listener 与源端数据 socket 的 TCP 缓冲请求 | 未设置，保持 OS 自动调优 |
| `--port-range A-B` | 接收端 TCP/QUIC 数据端口范围 | 无（临时端口） |
| `--data-bind ADDR` | direct/auto 接收端监听 IP；默认双栈通配；仅 direct/auto | 无 |
| `--data-host HOST` | 通知源端直连的接收端地址；未设置时源端取 `SSH_CONNECTION`；仅 direct/auto | 无 |
| `--ssh-carriers auto\|1\|2\|3` | 反向 SSH 数据承载数：auto 取 `min(3, parallel)`；显式 N 须 `N <= parallel`；仅 ssh/auto 生效，direct 不建反向承载 | auto |
| `--ssh PATH` | SSH 可执行文件 | `ssh` |
| `--remote-bin PATH` | 源端 qsync 路径 | `qsync` |
| `--verbose` | 详细日志到 stderr（同时传给源端 sender） | false |

`qsync receive` 默认 `--data-path ssh`，数据经 loopback + SSH 反向 TCP
隧道并要求源端 sshd 允许 remote forwarding；默认 `--ssh-carriers auto`
按 `min(3, parallel)` 启动固定数量的独立反向 SSH 承载，`--ssh-carriers 1`
保持单隧道兼容行为。`--data-path direct|auto` 启用直连 TCP/QUIC，复用
`qsync send` 的连接、BBR、`flow_balance`、socket buffer、QUIC 多连接和
`--write-mode direct` 能力。`--data-bind`、`--data-host` 仅用于
direct/auto；`--protocol quic` 与 `--data-path ssh` 互斥；`--socks5*`、
`--server-socket`、`--blake3` 仍不支持（参数错误退出码 2）。隐藏子命令
`qsync sender --stdio` 仅由 `qsync receive` 通过 SSH 启动，不面向用户。
`--bw-limit` 的速率单位、边界和帧粒度与 `qsync send` 相同（见上文），
在源端 sender 生效；低速设置需同时调大本端 `--idle-timeout`，并确保源端
qsync 支持该参数。

### `qsync server`

```text
# 默认一次性模式（由 send 通过 SSH 启动）
qsync server --stdio [--transport tcp|quic|both] [--checkpoint-bytes SIZE] \
  [--checkpoint-interval DURATION] [--idle-timeout DURATION] \
  [--port-range A-B] [--quic-connections N] [--quic-udp-buffer SIZE] \
  [--tcp-socket-buffer SIZE] [--write-mode buffered|direct] [--verbose]

# 常驻模式（TCP/QUIC/both）
qsync server --control-socket PATH [--transport tcp|quic|both] [server options]
qsync server --start --control-socket PATH [--transport tcp|quic|both] [server options]
qsync server --stop --control-socket PATH
```

`--stdio` 是内部接收端命令，通常不需要手工执行；它由 `qsync send` 通过 SSH
启动。`--transport` 由 `qsync send` 根据 `--protocol` 传入；
`--checkpoint-bytes`、`--checkpoint-interval`、`--idle-timeout` 也由
`qsync send` 自动传入，手工执行时才需要显式指定。`--tcp-socket-buffer` 可
由 `qsync send` 透传，也可在手工启动 server 时显式指定；在发送 `ready` 前
设置到 TCP listener，accepted socket 继承该设置。`--write-mode` 同样由
`qsync send --write-mode direct` 透传给一次性 server，或在常驻 server 启动时
指定；`direct` 的不支持回退语义见第 9 节。`qsync server` 不接受
`--bw-limit`；限速属于发送端参数，`send --server-socket` 时在发送端本地
生效。

`--control-socket` 启动前台常驻 server；`--start` 派生后台常驻进程并在
就绪后输出 pid/socket；`--stop` 通过控制 socket 停止并清理。常驻模式支持
`--transport tcp|quic|both`（默认 tcp），`--quic-connections` 等 server 侧
参数在启动时固定；`--start`/`--stop` 需要免密 SSH 或本机执行；`--attach`
是供 `qsync send --server-socket` 使用的内部中继命令。每次会话的 QUIC
endpoint 和证书都会重建并在会话结束后释放。

### 内部常量

以下值不暴露为参数：帧缓冲 1 MiB、`--parallel` 上限 32、chunk 4～64 MiB、
`ready`/`config`/`result` 超时、接收端 accept timeout 60 秒、TTY 进度刷新
1 秒、非 TTY 进度输出间隔 10 秒。
它们是协议约束或安全边界。

## 11. 安全边界

- 默认 `auto` 的数据面可能是**明文 TCP**（BBR 可用或低 RTT 探测时），
  只用于可信局域网。QUIC 数据面使用 TLS（临时自签证书，BLAKE3 指纹经
  SSH 下发并 pin）；`auto` 回退 TCP 时没有这层加密。
- `--data-path ssh`（或 `auto` 回退到隧道）时，TCP 数据连接经 SSH `-L`
  转发，隧道内的数据由 SSH 加密；直连 TCP 仍是明文。SSH 隧道只支持 TCP，
  默认 `--ssh-carriers auto` 使用最多 3 条固定隧道，吞吐受隧道数和单个
  SSH 连接限制。
- `--data-path socks5` 的数据连接经外部 SOCKS5 代理的 TCP `CONNECT`；SOCKS5
  不加密，发送端到代理的链路和文件内容为明文，代理不在本机时不要用于
  不可信网络。该模式只支持 TCP，不支持 QUIC/UDP。
- 常驻 server 的控制入口只监听本机 Unix socket（权限 0600），不新增用户
  鉴权；能访问该 socket 或对应 SSH 账号的用户可提交传输、覆盖目标文件。
  node-agent/外部程序与 SSH 用户应使用同一 UID，不要把 socket 放在共享可写
  目录。常驻模式支持 TCP/QUIC，默认 `--transport tcp` 不额外开放 UDP 端口；
  启用 QUIC 时需要按 3.7 节放行 UDP 数据端口。每个 QUIC 会话使用经 SSH
  控制信道下发的临时证书指纹 pin，证书随会话销毁。
- 证书指纹错误或 TLS alert 不会降级到 TCP；UDP 被挡、握手超时才会回退，
  因此需要强制加密时使用 `--protocol quic`，失败即失败。
- 直连模式下 SSH 只保护控制面；TCP 数据连接的 token 也以明文传输。
- 不要把 TCP 数据端口暴露到不可信网络；需要跨不可信网络时，使用 VPN、
  受控隧道、`--data-path ssh` 或显式 `--protocol quic`。
- 接收端使用专用用户和专用 key；多租户环境建议通过 sshd 的 forced command
  或包装脚本限制为 qsync 所需命令。
- qsync 不实现 node-agent；node-agent 的密钥、配额、路径限制由计算框架负责。

## 12. 已知限制

- 只传单个普通文件；不支持目录、多文件、递归同步。
- 不支持压缩、去重、增量差异。
- TCP 数据面不加密；`auto` 可能选择或回退到 TCP。需要强制加密时使用
  `--protocol quic`。
- 不支持自动重连；断线后重跑同一命令续传。
- 不支持 NAT 穿透或服务发现；仅 SSH 可达时 `qsync send` 使用
  `--data-path ssh` TCP 转发（需要 `AllowTcpForwarding`，不支持 QUIC/UDP，
  吞吐低于直连；默认 `--ssh-carriers auto` 最多 3 条 `ssh -N -L` 隧道，
  `--ssh-carriers 1` 保持单隧道；窗口后或传输中隧道退出不动态替换，重跑
  按 `.part`/`.meta` 续传）；`qsync receive` 默认使用反向 SSH TCP 隧道，
  直连可达时可用 `--data-path direct|auto`。
- 接收端发起 SSH 拉取使用 `qsync receive`（见 3.5.1）：默认 `--data-path
  ssh` 使用 loopback + 反向 SSH TCP 隧道，要求源端 sshd 允许 remote
  forwarding 且源端安装包含隐藏 `sender --stdio` 的同版本 qsync；默认
  `--ssh-carriers auto` 使用 `min(3, parallel)` 条独立反向 SSH 承载
  （`--ssh-carriers 1` 保持单隧道），最多 3 条，不做运行时增益扩容。
  可选 `--data-path direct|auto` 直连 TCP/QUIC（直连 TCP 为明文，需接收端
  放行端口且源端可达）。不支持 SOCKS5、自动重连或常驻 receive，不提供
  `--blake3`。
- 需要统一代理出口时使用 `--data-path socks5`（SOCKS5 TCP `CONNECT`，支持
  可选用户名/密码；不支持 `UDP ASSOCIATE`、QUIC/UDP；代理不加密，吞吐受
  代理实现和路径限制）。该路径已通过 fake SOCKS5 e2e 和 1 GiB 真实代理
  （本机 OpenSSH 动态转发）传输/续传验证；认证、远端代理和正式性能基准
  仍需按环境验证。
- 常驻 server 为串行会话（同一时间一个传输）；并发 attach 立即返回 busy
  错误，不排队。支持 TCP/QUIC/both，但每次会话独立创建并销毁 QUIC
  endpoint，不跨会话复用连接或长期持有 endpoint；不做控制面用户鉴权、配置
  热加载或服务管理器；`--start` 的后台日志丢弃，需要日志时使用前台托管。
- 显式 `--protocol quic` 的吞吐可能明显低于 TCP：10GE LAN 实测约
  65 MiB/s vs TCP 1100+，新内核 WAN 也低于 TCP+BBR。默认 `auto` 会在
  LAN 和新内核选 TCP；QUIC 主要用于无法启用内核 BBR 的 WAN 发送端，
  或需要强制加密时。
- 老内核发送端在 1 Gbps 满速时 QUIC 的 CPU 余量不足；目标部署应低于
  1 Gbps，或先在目标硬件上做 CPU/窗口调优。
- 不保留源文件 mode/mtime/xattr；目标权限由接收端 umask 决定。
- 不做默认全文件校验；传输正确性依赖帧/chunk 校验和最终提交语义。
- IPv6 双栈监听已在 loopback 自动化测试中验证；跨机 IPv6 路径、防火墙和 NAT
  场景尚未实测。
- 自动 bond 流均衡只适用于 Linux 发送端多 slave bond 的直连 TCP 多连接，
  且仅在源端口参与哈希的策略（如 `layer3+4`/`encap3+4`）下生效；
  `layer2+3`/`layer2` 等策略检测后回退普通连接，不自动配置额外源 IP 或
  bond/交换机参数。
