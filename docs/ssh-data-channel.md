# SSH 数据通道保底设计

- **状态**：核心实现与 fake SSH 自动化测试完成（2026-12-15）；真实
  OpenSSH、SSH config 别名、`ProxyJump`、仅 SSH 防火墙和容器 10 GiB
  验证待执行。
- **目标**：当 SSH 控制通道可达、但接收端数据端口无法从发送端直连时，允许
  数据面经由同一 SSH 路径转发，保证 10 GiB 以上单文件传输仍能完成。
- **范围**：在现有控制面/数据面分离架构上增加 SSH TCP 转发回退；不改变
  56 B 帧、BLAKE3 校验、chunk、checkpoint、meta 和恢复语义。
- **非目标**：UDP/QUIC 经 SSH 转发、NAT 打洞、自动重连状态机、常驻 server、
  目录/多文件，以及把数据直接混入 JSON Lines 控制流。

## 1. 背景与问题

当前 `qsync send` 通过 SSH 启动一次性 `qsync server --stdio`，控制消息走
SSH stdio，数据面由发送端直连接收端 `ready` 返回的 TCP/QUIC 端口。直连
依赖以下全部条件同时成立：

1. 发送端能解析并访问目的主机；
2. 接收端数据端口从发送端可达；
3. 防火墙/NAT 允许对应 TCP（以及显式 QUIC 时的 UDP）端口；
4. SSH 目标名、DNS 名和数据地址一致。

在 SSH 跳板（`ProxyJump`）、SSH config 别名、仅允许 SSH 的防火墙、NAT
未映射数据端口等场景中，控制通道可以成功，但直连数据端口失败。用户不
需要理解这些差异，只要求：**SSH 能走通，数据也能走通**。

## 2. 方案比较

| 方案 | 说明 | 结论 |
|---|---|---|
| A. 直连数据面 | 当前默认，TCP/QUIC 直连接收端端口 | 保留为首选，性能最好 |
| B. 独立 SSH 本地端口转发（`ssh -N -L`） | 复用同一 SSH 目标和 OpenSSH 配置，在发送端建立本地监听，经 SSH 转发到接收端 `127.0.0.1:tcp_port` | **采用**；兼容 ProxyJump，不改控制协议 |
| C. 通过控制 SSH 的 stdio 复用数据 | 在 JSON Lines 控制流中引入二进制多路复用 | 暂不采用；需改控制协议，存在队头阻塞和单流吞吐限制 |
| D. 复用控制 SSH 的 ControlMaster 转发 | 通过 ControlMaster socket 动态加 `-L` | 暂不采用；依赖 OpenSSH 特性，进程和 socket 生命周期更复杂 |
| E. 反向连接/NAT 打洞 | 接收端主动连发送端或穿透 NAT | 不在本设计范围 |

选择方案 B 的理由：

- 控制通道保持现有 JSON Lines 协议和 `session.rs` 行为不变。
- 复用系统 `ssh` 的认证、host key、`~/.ssh/config`、`ProxyJump` 和端口
  转发配置，不新增 SSH 实现。
- 接收端 server 不需要知道数据来自直连还是 SSH 隧道：转发目标仍是
  `127.0.0.1:<ready.tcp_port>`，token 认证和数据帧协议保持不变。
- 一个 `ssh -N -L` 进程的本地监听可承载多个 TCP 并发连接（`--parallel`），
  不需要为每条数据连接启动一个 SSH 进程。
- SSH 隧道本身提供传输加密；TCP 数据面在隧道内不再直接暴露明文。

限制：

- OpenSSH `-L` 只转发 TCP，**隧道模式必须使用 TCP 数据面，不能使用 QUIC**。
- 需要目标 sshd 允许端口转发（默认 `AllowTcpForwarding yes`）；若被禁用，
  本设计无法回退，必须明确报错。真正的 stdio 复用保底留作后续独立设计。
- 数据吞吐受单个 SSH 连接、cipher 和 TCP 流限制，明显低于直连；它只作为
  可达性保底，不应改变直连优先策略。

## 3. CLI 与行为

新增发送端参数：

```text
--data-path auto|direct|ssh    数据通道路径；默认 auto
```

| `--data-path` | `--protocol` | 行为 |
|---|---|---|
| `auto`（默认） | `tcp` | 先直连 TCP；若未建立任何数据连接则回退 SSH TCP 隧道 |
| `auto` | `quic` | 只走直连 QUIC；失败直接报错，不自动改走 TCP 隧道 |
| `auto` | `auto` | 保持现有 TCP/QUIC 选择；仅当最终选择 TCP 时允许直连失败后回退 SSH 隧道；选择 QUIC 后失败不隧道 |
| `direct` | 任意合法值 | 保持当前行为，只允许直连；用于调试和性能对比 |
| `ssh` | `tcp` / `auto` | 强制 TCP，启动时直接建立 SSH 隧道，不尝试直连，不探测 QUIC |
| `ssh` | `quic` | 配置错误，退出码 2；QUIC/UDP 不能经 OpenSSH TCP 转发 |

约定：

- `--data-path auto` 保留现有直连路径为默认；只有在直连失败且尚未建立任何
  数据连接时才启动隧道。直连正常时不会额外启动 SSH 进程。
- `--data-path ssh` 下 `auto` 不再启动 QUIC 探测，server 以 TCP-only 启动，
  使用 TCP 的 chunk/inflight 默认值。
- `--data-path direct` 可作为旧的严格直连行为的显式开关。
- 不新增 `--data-host`；直连仍使用目的 host，隧道固定转发到接收端
  `127.0.0.1:<ready.tcp_port>`。`--data-host`/外部端口映射若后续需要，
  单独设计。
- 控制协议版本和 `ready` 消息不改；所有版本兼容逻辑保持不变。

## 4. 执行流程

### 4.1 控制与传输选择

1. 解析参数，校验 `--data-path`；`ssh` 与 `quic` 组合直接返回配置错误。
2. 计算 `server_transport`：
   - `data_path == ssh` 时强制 `Tcp`；
   - 其余情况保持现有 `protocol`/BBR 探测规则。
3. 启动控制 SSH 进程，接收 `Ready`（`tcp_port`、可选 QUIC 信息、token）。
4. 选择 transport：
   - `data_path == ssh`：要求 `tcp_port` 存在，直接选择 `Transport::Tcp`；
   - `data_path == auto/direct`：沿用现有 `auto_select` 和显式协议逻辑。
5. 发送 `FileInfo`，接收 `Config`，准备发送端状态和 resume bitmap。

### 4.2 数据连接与回退

- `data_path == ssh`：
  1. 启动 SSH 隧道（见 §5）；
  2. 将 `parallel` 条数据连接全部连接到本地转发端口；
  3. 进入现有 TCP 发送流程。
- `data_path == direct`：
  - 保持当前直连逻辑，不启动隧道。
- `data_path == auto`：
  - 若最终 transport 为 `Quic`：保持直连 QUIC；失败返回数据连接错误。
  - 若最终 transport 为 `Tcp`：
    1. 先尝试直连 TCP；
    2. 若地址解析失败或**没有任何一条**数据连接建立成功，则启动 SSH
       TCP 隧道并把全部 `parallel` 条连接转到隧道；
    3. 若已有部分直连连接建立后才失败，不混用直连和隧道，直接报错；重跑
       命令会按既有 `.part`/`.meta` 机制续传；
    4. 若隧道也失败，返回包含排查提示的错误（数据端口、防火墙或
       `AllowTcpForwarding`）。

说明：server 在发送 `Config` 后开始等待恰好 `parallel` 条 TCP 数据连接，
accept 超时为现有默认（60 秒）。直连失败后启动隧道必须在 accept 超时内
完成；`--connect-timeout` 继续控制单次直连/隧道连接尝试的超时。

## 5. SSH 隧道实现

### 5.1 启动命令

隧道使用与控制通道相同的 `--ssh` 可执行文件和同一个 `ssh_target`：

```text
ssh -o BatchMode=yes \
    -o ServerAliveInterval=15 \
    -o ServerAliveCountMax=4 \
    -o ExitOnForwardFailure=yes \
    -N \
    -L 127.0.0.1:<local_port>:127.0.0.1:<ready.tcp_port> \
    -- <ssh_target>
```

要点：

- 不传远端命令，使用 `-N`；远端目标固定为接收端 loopback 的 TCP 端口。
- 本地监听固定绑定 `127.0.0.1`，避免在发送端其他接口暴露临时数据端口。
- 复用 `ProxyJump`/`~/.ssh/config` 等 OpenSSH 配置；跳板路径由 OpenSSH
  处理。
- `ExitOnForwardFailure=yes` 用于尽早暴露本地监听或转发建立失败。
- stderr 沿用现有 SSH 的诊断输出方式，便于定位认证/转发被禁问题。

### 5.2 本地端口与就绪

- 启动前通过绑定 `127.0.0.1:0` 的临时 `TcpListener` 获取空闲端口，读取
  端口后释放，再传给 `-L`。若发生极小的端口竞争导致隧道退出，可有限次
  重新分配端口重试。
- **不要用探测连接判断就绪**：server 会按 `parallel` 接收数据连接，额外
  探测连接会被当作真实数据连接。改为在 connect 阶段对本地转发端口做
  短间隔重试，直到超时或 SSH 子进程提前退出。
- 每次连接检查 tunnel 子进程状态；若子进程已退出，立即返回错误而不是等满
  整个 connect timeout。

### 5.3 连接与生命周期

- 所有 `parallel` 条数据连接都连接同一个本地端口；OpenSSH 会为每条 TCP
  连接建立独立的转发通道，接收端 server 仍按原有 `parallel` 逻辑接受。
- 本地 socket 设置 `TCP_NODELAY`；不需要在 loopback 上启用 BBR，数据真正
  经过的 WAN/TCP 路径由 SSH 连接本身决定。
- 隧道在发送阶段全程存活；正常完成、错误返回和提前取消时都必须 kill 并
  wait 子进程，避免遗留 `ssh -N` 进程。
- 隧道失败错误统一为 `QsyncError::DataConnection`（退出码 4）；启动 SSH
  进程本身失败可作为 `QsyncError::Ssh`（退出码 3），但错误文本必须包含
  "SSH data tunnel" 线索。
- 若 sshd 禁止转发，连接可能表现为本地连接被重置或立即关闭；错误消息应
  提示检查 `AllowTcpForwarding`，不要无限重试。

## 6. 代码结构与实施步骤

预计改动集中在 `crates/qsync`，不改 `qsync-core` 数据帧/状态机：

1. `crates/qsync/src/cli.rs`
   - 增加 `DataPath` 枚举和 `--data-path` 参数（默认 `auto`）；
   - 参数校验和 `server_transport` 决策接入 `data_path`。
2. `crates/qsync/src/ssh.rs`
   - 增加隧道参数构造、本地空闲端口分配、`SshTunnel` 启动/存活检查/
     `Drop` 清理；
   - 复用控制 SSH 的基础选项，避免两处参数漂移。
3. `crates/qsync/src/client.rs`
   - 把数据连接拆分为直连 TCP、直连 QUIC 和 SSH TCP 隧道路径；
   - 实现 `auto` 的“零连接成功才回退”规则和隧道连接重试；
   - 保持现有 QUIC 检测、transport 选择、resume 和错误码路径。
4. 测试与验证：
   - 单元测试：CLI 默认/非法组合、隧道参数、端口分配、错误映射；
   - e2e：现有 fake SSH 直连测试不回归；增加可模拟 `-L` 的 fake SSH
     wrapper，覆盖显式隧道、直连失败自动回退、部分连接失败不回退、隧道
     进程清理；
   - 失败路径：禁用转发/SSH 退出/连接超时/`--protocol quic --data-path ssh`；
   - 真实 OpenSSH、SSH config 别名、ProxyJump、仅 SSH 防火墙和 10 GiB
     续传验证放到容器/跨机测试；注意转义、路径和 SSH 配置不进入仓库。
5. 文档同步：
   - `docs/user-guide.md`：新增参数、ProxyJump/防火墙/NAT 使用方式、
     `AllowTcpForwarding` 前提和隧道性能/安全说明；
   - `docs/v0.1-implementation-spec.md`：CLI 表和数据连接寻址；
   - `docs/roadmap.md`、`AGENTS.md`、`docs/README.md`：阶段状态和设计索引；
   - 不记录部署主机、地址或接口等环境细节。

## 7. 验收条件

- 现有直连 TCP/QUIC/auto 测试、性能基线和退出码不回归。
- 在 SSH 控制可达、直连数据不可达的条件下：
  - `--data-path ssh` 完成 10 GiB 传输，SHA 一致，无 sidecar 残留；
  - `--data-path auto` 在直连失败后成功回退隧道；
  - `--data-path direct` 仍明确失败；
  - `--protocol quic --data-path ssh` 返回参数错误；
  - 使用 `ProxyJump` 或 SSH config 别名时，控制通道和隧道数据通道均成功；
  - kill -9 后续传在隧道模式下保持正确。
- 每个路径退出/错误后无遗留 `ssh -N` 子进程；直连成功时不启动隧道进程。
- 明文 TCP 的既有安全边界文档更新：隧道内数据由 SSH 保护；直连 TCP 仍
  是明文，QUIC 保持 TLS。
