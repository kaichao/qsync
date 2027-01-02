# SSH 数据通道保底设计

- **状态**：方案评审完成（2026-12-22），采用独立 `ssh -N -L` 隧道，
  不复用控制 SSH stdio；核心实现与 fake SSH 自动化测试完成（2026-12-15）；
  真实 OpenSSH 容器和跨机 10GE 验证完成（2026-12-22）：显式隧道、`auto`
  回退、SSH config 别名、`ProxyJump`、`AllowTcpForwarding` 禁用错误路径、
  1 GiB kill -9 续传和跨机 10 GiB 传输通过；2026-12-26 真实跨机 10GE
  收尾用接收端 iptables 完成端口段阻断、`auto` 回退和放行验证（主机
  iptables，非物理硬件防火墙或云安全组）。2026-12-30 完成并实现 SSH pull
  反向模式 `qsync receive`（§9）；fake SSH e2e 与真实 OpenSSH 容器
  128 MiB 传输、512 MiB kill -9 续传、`AllowTcpForwarding=no` 错误路径
  和进程清理验证通过。2027-01-02 实现 `qsync send` 多 SSH 隧道支持
  （`--ssh-carriers auto|1|2|3`，默认 `auto = min(3, parallel)`；独立
  `ssh -N -L` 最多 3 条，数据流按 `i % N` 轮询，额外隧道失败降级，主/额外
  隧道启动失败端口重试统一为最多 3 次）；fake SSH e2e、fmt/clippy 和
  workspace 测试通过，真实 OpenSSH 多隧道及吞吐验证待执行（§10）。
- **目标**：当 SSH 控制通道可达、但接收端数据端口无法从发送端直连时，允许
  数据面经由同一 SSH 路径转发，保证 10 GiB 以上单文件传输仍能完成。
- **范围**：在现有控制面/数据面分离架构上增加 SSH TCP 转发回退；不改变
  56 B 帧、BLAKE3 校验、chunk、checkpoint、meta 和恢复语义。
- **非目标**：UDP/QUIC 经 SSH 转发、NAT 打洞、自动重连状态机、常驻 server、
  目录/多文件、无 SSH 的独立接收控制面，以及把数据直接混入 JSON Lines
  控制流。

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
| B. 独立 SSH 本地端口转发（`ssh -N -L`） | 复用同一 SSH 目标和现有 sshd 监听端口，在发送端建立本地监听，经 SSH 转发到接收端 `127.0.0.1:tcp_port` | **采用**；不需要新增 SSH 服务端端口，兼容 ProxyJump，不改控制协议 |
| C. 通过控制 SSH 的 stdio 复用数据 | 在 JSON Lines 控制流中引入二进制多路复用 | 不采用；需改控制协议，控制与数据共享单一 SSH session channel，存在队头阻塞和单流吞吐限制 |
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
  本设计无法回退，必须明确报错。控制 SSH stdio 复用不采用，只有在未来
  明确需要支持禁用端口转发的受限 sshd 时再单独立项评估。
- 单隧道数据吞吐受单个 SSH 连接、cipher 和 TCP 流限制，明显低于直连；
  它作为可达性保底不改变直连优先策略。2027-01-02 已支持固定最多 3 条
  独立 `ssh -N -L` 隧道（`--ssh-carriers`，默认 `auto = min(3, parallel)`），
  数据流按 `i % N` 轮询；仍不作为 10GE/50GE 线速方案，详见 §10。

### 2.1 评审结论（2026-12-22）

独立 `ssh -N -L` 隧道与控制 SSH stdio 复用对比：

| 维度 | 独立 `ssh -N -L` 隧道 | 控制 SSH stdio 复用 |
|---|---|---|
| 协议与代码改动 | 不改控制协议、帧格式和接收端 TCP 路径 | 需新增二进制帧、多路复用、双向流控和错误处理，控制协议要升级，收发两端都要改 |
| 控制面隔离 | 控制 JSON 与数据分离，大流量不会阻塞控制消息和 ACK | 控制与所有数据共享同一 SSH session channel，存在队头阻塞 |
| 并行与流控 | 每条数据 TCP 是独立 SSH `direct-tcpip` channel，有独立窗口，`parallel` 语义不变 | 多条逻辑流共享单个 session channel 和同一条外层 TCP，逻辑多路复用无法消除底层窗口限制 |
| 性能扩展 | 单隧道通过多个 `direct-tcpip` channel 传输，保持单进程，不引入多隧道复杂度 | 只能围绕一条控制 SSH 外层连接优化，单线程加密和单 TCP 流瓶颈更集中 |
| 权限与兼容性 | 依赖 sshd `AllowTcpForwarding yes`，支持 `ProxyJump` 和 SSH config 别名 | 不依赖端口转发，但只在禁用 forwarding 的受限 sshd 场景有优势 |
| 安全与端口 | 复用现有 sshd 端口，不需要新增 SSH 服务端端口；接收端需保留 qsync 数据监听端口 | 可省略接收端 TCP 数据监听端口，但控制/数据混在一个通道 |
| 额外开销 | 额外一个 ssh 进程和一次认证握手，数据多两段 loopback TCP 拷贝；对 10 GiB 传输影响小 | 少一次握手和 loopback 拷贝，但协议复杂度和维护成本明显更高 |
| `auto` 回退衔接 | 天然支持直连失败后启动隧道 | 会话启动后需在 TCP 与 stdio 模式间切换，流程和兼容性复杂 |
| 结论 | **采用**，作为主要 SSH 数据通道 | **不采用**，仅在受限 sshd 需求明确时另行评估 |

补充说明：

- **不需要新增 sshd 监听端口**：隧道复用控制通道相同的 SSH 目标、现有
  sshd 端口和认证配置，不需要在服务端新开 SSH 端口或放行额外端口。
  接收端 qsync server 仍打开原有的数据监听端口，由接收端 sshd 在本机经
  `127.0.0.1:<ready.tcp_port>` 转发访问；发送端网络无需直接访问该数据端口。
- 2026-12-22 评审确定不为 SSH 数据通道修改控制协议，也不引入显式 cipher
  选择等复杂优化；只做低风险设置（如隧道禁用压缩）和健壮性完善，性能
  定位为可达性保底。2027-01-02 按 §10 实现固定最多 3 条 send 多 SSH
  隧道（默认 `--ssh-carriers auto`），仍不改控制协议。
- 通过 ControlMaster 给控制 SSH 动态加 `-L` 仍依赖端口转发且共享单条外层
  连接，生命周期更复杂，不作为主方案。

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
    -o Compression=no \
    -o ExitOnForwardFailure=yes \
    -N \
    -L 127.0.0.1:<local_port>:127.0.0.1:<ready.tcp_port> \
    -- <ssh_target>
```

要点：

- 不传远端命令，使用 `-N`；远端目标固定为接收端 loopback 的 TCP 端口。
- 本地监听固定绑定 `127.0.0.1`，避免在发送端其他接口暴露临时数据端口。
- 复用同一 SSH 目标和现有 sshd 端口/配置，不需要新增 SSH 服务端监听端口。
- 复用 `ProxyJump`/`~/.ssh/config` 等 OpenSSH 配置；跳板路径由 OpenSSH
  处理。
- `Compression=no` 避免用户 ssh_config 开启压缩时对不可压缩数据增加
  额外 CPU 和延迟；cipher 继续由 OpenSSH 按双方配置协商。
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
  这是 `--ssh-carriers 1` 的单隧道兼容行为；多隧道见 §10（2027-01-02
  已实现）。
- 本地 socket 设置 `TCP_NODELAY`；不需要在 loopback 上启用 BBR，数据真正
  经过的 WAN/TCP 路径由 SSH 连接本身决定。
- 隧道在发送阶段全程存活；正常完成、错误返回和提前取消时都必须 kill 并
  wait 子进程，避免遗留 `ssh -N` 进程。Linux 上为隧道子进程设置
  `PR_SET_PDEATHSIG=SIGTERM`，发送端进程被 SIGKILL 等异常终止时 `ssh -N`
  也会退出，不遗留本地监听端口和远端会话。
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
3. `crates/qsync/src/client/transport.rs`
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

## 8. 验证记录

2026-12-22 容器内真实 OpenSSH 验证（不记录部署环境细节）：

- `--data-path direct` 与 `--data-path ssh`（256 MiB、`parallel=8`）均通过，
  SHA-256 一致。
- `--data-path auto --protocol tcp` 在 SSH config 别名无法从发送端直连解析时
  回退到 SSH 隧道并通过；显式 `--data-path ssh` 经 `ProxyJump` 通过，SHA-256
  一致。
- 目标 sshd 设置 `AllowTcpForwarding=no` 时返回退出码 4，错误文本包含
  `SSH data tunnel` 和 `AllowTcpForwarding` 提示，发送端无残留 `ssh -N`。
- 1 GiB `--data-path ssh` 传输中 kill -9 发送端后重跑续传成功（8/64 chunk
  复用，SHA-256 一致）；Linux `PR_SET_PDEATHSIG` 生效，无遗留 `ssh -N`
  进程。

2026-12-22 真实跨机 10GE 验证（1 GiB、`parallel=8`，不记录部署环境细节）：

- `--data-path direct` 1105.4 MiB/s，`--data-path ssh` 172.6 MiB/s，SHA-256
  一致（单次功能验证，非性能基准）。
- `--data-path auto --protocol tcp` 在 SSH config 别名无法从发送端解析时
  回退到 SSH 隧道并通过；显式 `--data-path ssh` 通过 `ProxyJump` 转发包装
  验证，SHA-256 一致。
- 隧道传输中 kill -9 发送端后重跑续传成功（8/64 chunk 复用，SHA-256
  一致），发送端无遗留 `ssh -N`。
- 10 GiB `--data-path ssh` 传输通过（`parallel=8`，163.0 MiB/s，640 chunks，
  SHA-256 一致，无 sidecar 残留）。

2026-12-26 真实跨机 10GE 收尾验证（v0.9.0 发布二进制、1 GiB、`parallel=8`）：

- `--data-path ssh` 165.1 MiB/s，SHA-256 一致（日志 `data_path=Ssh`）。
- 接收端 iptables 临时 DROP 发送端到 `41011:41020` 时：`--data-path direct`
  返回 rc=4（连接超时，目标未生成）；`--data-path auto` 回退 SSH 隧道成功
  （165.6 MiB/s，SHA-256 一致，日志含
  `falling back to SSH data tunnel`）；允许端口 41200 直连 1115.3 MiB/s；
  规则已删除且 `iptables -S INPUT` 恢复基线。
- 边界：主机 iptables 验证，非物理硬件防火墙或云安全组。

## 9. qsync receive：SSH pull 反向模式（已实现）

- **状态**：最小设计复查并实现（2026-12-30）；fake SSH e2e 和真实
  OpenSSH 容器验证通过（§9.9）。2027-01-02 实现阶段 1 数据通路扩展：
  新增 `--data-path direct|auto`、直连 TCP/QUIC、`--data-bind`/
  `--data-host`、可见参数复用 send 连接栈（详见 §9.10）；同日实现阶段 2
  固定最多 3 条独立反向 SSH 数据承载（`--ssh-carriers auto|1|2|3`，默认
  `auto = min(3, parallel)`，主 SSH 承载控制与承载 1，额外 `ssh -N -R`
  承载 2/3，隐藏 sender 接收重复 `--connect` 并按 `i % N` 轮询流分配，
  详见 §9.11）。默认仍为 `--data-path ssh`（loopback + 反向 SSH TCP
  隧道），不改变现有 `qsync send`、`--data-path ssh`、`qsync server`
  的行为或控制协议；不做运行时增益扩容/弹性加流。设计见
  [receive-data-path-optimization.md](receive-data-path-optimization.md)。
- **动机**：存在只能由接收端主动 SSH 到源端的场景（例如在目标机登录后从
  源机拉取文件，源机不能反向 SSH 到目标机，数据端口也不可达）。现有 push
  模型要求发送端能 SSH 到接收端，无法启动 `qsync server --stdio`。
- **定位**：受限网络下的可达性保底，不替代直连 `qsync server` 或 QUIC
  高性能路径；只保证基本传输、校验和续传。与
  [roadmap.md](roadmap.md) §2.4 的“无 SSH 独立接收”是两条不同需求，
  不合并实施。

### 9.1 范围与边界

- **做**：接收端运行 `qsync receive <user@host:/path> <local-dest>`，主动
  SSH 到源端启动隐藏的 `qsync sender --stdio`；控制消息走 SSH stdio，数据
  走独立帧。默认 `--data-path ssh` 经同一 SSH 的 `-R` 反向端口转发 TCP 回
  接收端；阶段 1 增加 `--data-path direct|auto` 直连反向 TCP/QUIC 和可配置
  监听，复用控制协议 v3、56 B 帧、token、checkpoint、`.part`/`.meta` 和
  续传语义。阶段 2 增加固定最多 3 条独立反向 SSH 数据承载（主控制 SSH +
  额外 `ssh -N -R`），`parallel` 条流按 `i % N` 轮转到各承载。
- **不做**：把数据混入控制 stdio；SOCKS5 receive；常驻 receive server；
  自动重连；目录/多文件；无 SSH 独立控制面；`--blake3`（避免污染控制
  stdout）；运行时自适应承载扩容/弹性加流；NAT 穿透或 UDP 打洞。
- **前提**：
  - 接收端能以密钥方式免密（`BatchMode=yes`）SSH 到源端；可使用
    `~/.ssh/config` 别名和 `ProxyJump`。
  - 源端安装包含 `sender --stdio` 的同版本 qsync；旧版本无该隐藏子命令。
  - 源端 sshd 允许 remote TCP forwarding（`AllowTcpForwarding yes` 或
    `remote`；若配置了 `PermitListen`，需允许 `127.0.0.1` 上的转发端口）。
  - 源端和接收端 loopback 可用；不需要在源端放行 qsync 数据端口，也不需要
    源端访问接收端。

### 9.2 CLI 与参数归属

```text
qsync receive <user@host:/path/file> <local-dest> [options]
```

| 参数 | 归属 | 说明 |
|---|---|---|
| `--overwrite` | 本地接收端 | 覆盖本地目标或重置本地残留；不使用远端 `FileInfo.overwrite` |
| `--checkpoint-bytes` / `--checkpoint-interval` | 本地接收端 | 沿用现有默认 16 MiB / 100 ms |
| `--idle-timeout` | 本地接收端；非默认值透传远端 sender | 沿用默认 60 s；远端 sender 的 QUIC 连接空闲超时同值 |
| `--write-mode` | 本地接收端 | `buffered` / `direct`，语义同现有 receiver |
| `--parallel` / `--chunk-size` / `--inflight-chunks` | 远端发送端 | 与 `qsync send` 相同的取值范围和 TCP 默认值 |
| `--memory-limit` | 远端发送端 | 源端发送内存预算；接收端沿用现有预算检查 |
| `--connect-timeout` | 远端发送端 | 远端 sender 连接本机反向转发端口/接收端直连地址的单次超时 |
| `--data-path` | 本地接收端（透传给远端 sender） | `ssh`（默认，反向 SSH TCP）、`direct`（源端直连接收端）、`auto`（直连优先，零条直连成功回退 SSH） |
| `--ssh-carriers` | 本地接收端（连接端点列表传给远端 sender） | `auto`（默认，`min(3, parallel)`）/ `1` / `2` / `3`；显式 N 须 `N <= parallel`；仅 ssh/auto 生效，direct 不建反向承载 |
| `--protocol` | 本地接收端 + 远端发送端 | `auto`（默认）/`tcp`/`quic`；QUIC 只走直连，`quic` 与 `ssh` 路径互斥 |
| `--quic-connections` / `--quic-udp-buffer` | 本地接收端 QUIC 服务与远端 sender | 1..=16、默认 64 MiB 总预算；仅直连路径使用 |
| `--tcp-socket-buffer` | 接收端 listener + 远端 sender | 可选 SO_RCVBUF/SO_SNDBUF 请求，未设置保持 OS 自动调优 |
| `--port-range` | 本地接收端 | 接收端 TCP/QUIC 数据端口范围；未设置用临时端口 |
| `--data-bind` | 本地接收端 | direct/auto 接收数据监听地址；未设置双栈通配；ssh 模式拒绝 |
| `--data-host` | 远端 sender（advertise） | direct/auto 接收端直连地址；未设置时远端 sender 取 `SSH_CONNECTION` 客户端 IP；ssh 模式拒绝 |
| `--ssh` | 本地接收端 | SSH 可执行文件，默认 `ssh` |
| `--remote-bin` | 本地接收端 | 源端 qsync 路径，默认 `qsync` |
| `--verbose` | 两端 | 本地与远端日志输出到 stderr |

- 本地目标路径沿用现有路径语义（不能是目录或以 `/` 结尾）；本地路径只用于
  本地 Receiver，不传给源端。非 UTF-8 本地路径按 `PathBuf` 处理。
- 仍拒绝 `--socks5*`、`--server-socket`、`--blake3`，按参数错误返回
  （退出码 2）；`--data-bind`/`--data-host` 仅允许 direct/auto，
  `--protocol quic` 与 `--data-path ssh` 互斥；默认仍为 `ssh`。
- 隐藏内部命令：

```text
qsync sender --stdio --source PATH [--connect 127.0.0.1:PORT]... [options]
```

  - stdin/stdout 只承载 JSON Lines 控制协议；进度、统计和诊断全部写
    stderr，不能向 stdout 打印任何额外内容。
  - 不启动 SSH；`ssh` 路径只连接 `--connect` 指定的反向转发地址；
    `direct`/`auto` 可从 `--data-host` 或 `SSH_CONNECTION` 取得接收端
    地址，`auto` 使用 `--connect` 作为回退隧道端点。`--connect` 可重复，
    `parallel` 条流按 `i % N` 轮询分配到重复给出的 N 个端点。
  - 支持 `--data-path`、`--protocol`、`--data-host`、`--quic-connections`、
    `--quic-udp-buffer`、`--tcp-socket-buffer`、`--idle-timeout` 等隐藏参数，
    由 `qsync receive` 生成并 shell 转义。
  - 发送 `FileInfo` 时使用固定占位 `dest_path = "qsync-receive"` 和
    `overwrite = false`；本地接收端收到后强制替换为本地目标和本地
    `--overwrite`。

### 9.3 控制与数据流程

以下 1～7 为默认 `--data-path ssh` 的基础单承载流程；阶段 1 的
direct/auto/QUIC 差异见 §9.10，阶段 2 多承载（额外 `ssh -N -R` 与重复
`--connect` 轮询分配，默认 `auto = min(3, parallel)`）见 §9.11。

1. 接收端解析远端源 `user@host:/path`（复用 `parse_destination`），校验
   本地目标；在 `127.0.0.1:0` 绑定本地数据监听 `TcpListener`，得到端口 L。
   只绑定 IPv4 loopback，不暴露到外部接口。
2. 选择源端 loopback 上的转发端口 R，启动一个 SSH 进程，同时承载控制
   stdio 和反向转发（见 §9.4）：
   `ssh ... -R 127.0.0.1:R:127.0.0.1:L -- <source-target> "<remote-bin>
   sender --stdio --source <escaped-path> --connect 127.0.0.1:R ..."`。
3. 本地接收会话向 SSH stdin 写
   `Ready { protocol: 3, token, tcp_port: Some(L), quic: None }`；远端
   sender 从 stdin 读取，要求协议版本匹配且 `tcp_port` 存在。`Ready`
   中的 `tcp_port` 仍如实表示接收端本地监听端口 L；远端 sender 实际连接
   目标由隐藏参数 `--connect 127.0.0.1:R` 覆盖，不改变线上字段格式。
4. 远端 sender 统计源文件，发送
   `FileInfo { transport: Tcp, dest_path: "qsync-receive", overwrite: false,
   file_size, chunk_size, parallel, source }`。本地接收端校验协议字段后，
   将 `dest_path` 覆盖为本地 `local-dest`、将 `overwrite` 覆盖为本地
   `--overwrite`，调用现有 `Receiver::prepare` 打开本地 `.part`/`.meta`，
   返回 `Config { transfer_id, chunk_size, resume_bitmap, completed_chunks }`。
5. 远端 sender 向 `127.0.0.1:R` 建立恰好 `parallel` 条 TCP 数据连接并携带
   token；源端 sshd 为每条连接打开独立转发的 channel，接收端本地接收
   恰好 `parallel` 条连接到 `127.0.0.1:L`。之后进入现有 TCP 数据帧、
   ACK、checkpoint 和 commit 流程，`--parallel` 语义不变。
6. 发送完成后远端 sender 发送 `Finish`；本地 Receiver 执行现有最终
   `fdatasync`、rename、目录 fsync 和删除 `.meta`，返回 `Result`。远端
   sender 读取 `Result` 后退出；本地命令等待 SSH 子进程正常退出。
7. 进度和统计沿用发送端 stderr，经 SSH stderr 回到本地终端；本地 tracing
   也写 stderr。控制 stdout 不作为用户输出通道。

### 9.4 SSH 反向转发与端口处理

- 同一 SSH 进程承载控制 session channel 和 `-R` 转发的数据 channel，
  复用现有 sshd 监听端口和 OpenSSH 配置，不新增防火墙端口（阶段 1 的
  direct 模式不传 `-R`，见 §9.10）。
- 固定选项：`BatchMode=yes`、`ServerAliveInterval=15`、
  `ServerAliveCountMax=4`、`Compression=no`、`ExitOnForwardFailure=yes`
  （默认 ssh 路径；auto 路径省略 `ExitOnForwardFailure`，见 §9.10）。
- 转发规格固定为 `-R 127.0.0.1:R:127.0.0.1:L`；两端都只监听 loopback，
  不依赖 `GatewayPorts`，不暴露到外部接口。
- 不使用 `-R 0` 动态端口分配（需要解析 OpenSSH 分配的端口，增加兼容性
  复杂度），也不使用探测连接（探测连接会被接收端当作真实数据连接）。
- R 由接收端选择高位随机端口。若 SSH 在尚未收到任何控制消息、尚未创建
  `.part`/`.meta` 前因远端转发建立失败退出，最多重试 3 次并更换 R；
  本地 listener L 在重试期间保持绑定。最终失败返回现有 SSH/数据连接
  错误码，错误文本提示检查源端 `AllowTcpForwarding`、`PermitListen` 和
  `--remote-bin`。
- 单承载时所有 `parallel` 条数据连接连接同一个 `127.0.0.1:R`；OpenSSH
  为每条 TCP 建立独立转发 channel，与发送端 `-L` 隧道的语义一致。阶段 2
  多承载时 `parallel` 条流按 `i % N` 分配到 N 个承载端点，见 §9.11。
- Linux 上为 SSH 子进程设置 `PR_SET_PDEATHSIG=SIGTERM`；正常完成、错误
  返回和取消路径都必须 kill 并 wait SSH 子进程，避免遗留本地监听或远端
  sender 进程。

### 9.5 协议、安全与续传

- **协议**：控制协议保持 v3，不新增消息、字段或版本；`Ready.tcp_port`
  仍为接收端本地监听端口，`FileInfo.dest_path`/`overwrite` 在 receive
  模式由本地接收端强制覆盖。阶段 1 直连 QUIC 复用现有 `Ready.quic`
  证书指纹/端口字段和 `transport=quic`；`Ready.tcp_port` 在 Quic-only
  模式为 null。源端和接收端都需要包含隐藏 `sender --stdio` 的新版本
  二进制；旧源端会以远端命令失败退出（退出码 3）。
- **安全**：默认 `--data-path ssh` 的两端数据监听仍只绑定 loopback，数据
  经 SSH 加密；`direct`/`auto` 显式选择后接收端按 `--data-bind`/
  `--port-range` 监听（默认双栈通配），直连 TCP 为明文（与 `qsync send`
  直连模型一致），QUIC 使用证书 pin。接收端从不按远端
  `FileInfo.dest_path` 写入任意本地路径，也不接受远端决定 `overwrite`；
  本地目标路径不发送给源端；数据面保留 token 校验。源端运行由本地用户
  通过 SSH 启动的 qsync，与现有 `qsync send` 的信任边界一致。
- **续传**：`.part`/`.meta` 只存在于本地接收端。中断后重跑同一
  `qsync receive` 命令，本地 Receiver 按 bitmap 跳过已提交 chunk；源文件
  变化按现有 source identity 校验拒绝；目标已存在且无 `--overwrite` 返回
  现有目标错误；`--overwrite` 清理本地残留。不自动重连。
- **错误收尾**：本地接收端出错时先写 `Error` 并 flush 控制输出，关闭输入，
  有限等待 SSH 子进程退出后 kill；远端 sender 在握手前出错时发送控制
  `Error`，receive 模式接收端识别并沿用现有错误码映射；数据阶段远端
  sender 退出则通过 SSH/控制通道关闭使接收会话中止。正常完成后等待 SSH
  子进程退出并检查状态。
- **大文件**：协议本身不限制单文件大小；4 TB 等大文件沿用现有 chunk/meta
  设计。`.meta` 自 meta v2（2027-01-02）起为单文件快照 + 增量日志，常规
  checkpoint 只追加本次提交的增量记录，超过阈值才原子压缩快照，不再每次
  全量重写（见 [checkpoint-meta-optimization.md](checkpoint-meta-optimization.md)）；
  仍可按需在 `qsync receive` 上调大 `--checkpoint-bytes`/`--checkpoint-interval`
  （作用于本地接收端），代价是中断后重传窗口变大。不新增专门优化或自动
  调参。

### 9.6 代码结构与实施步骤

改动集中在 `crates/qsync`，不改 `qsync-core` 数据帧、checkpoint 或状态机：

1. `crates/qsync/src/cli.rs`：增加 `ReceiveArgs` 和隐藏
   `SenderStdioArgs`/命令，参数校验与不支持的参数拒绝。
2. `crates/qsync/src/main.rs`：分发 `receive` 和隐藏 `sender` 命令。
3. `crates/qsync/src/receive.rs`（新增）：绑定本地 loopback listener、
   选择 R、启动 SSH `-R`、重试、运行接收控制会话、等待/清理子进程。
4. `crates/qsync/src/session.rs`：把控制通道抽象为可复用接口，区分
   SSH 子进程控制通道和本地 stdio 控制通道。
5. `crates/qsync/src/client.rs` 与 `client/stdio.rs`：拆出控制握手/收尾与 sender 执行辅助，
   供普通 `send` 与 `sender --stdio` 共用；保持 `qsync send`
   行为、输出和错误码不变；确保 sender-stdio 的 stdout 纯控制。
6. `crates/qsync/src/server.rs`：小重构，允许接收路径注入预绑定的
   loopback listener，并对 `FileInfo.dest_path`/`overwrite` 做接收端覆盖；
   现有 `server --stdio`、常驻 server 和 QUIC 路径不变。
7. `crates/qsync/src/ssh.rs`：反向转发规格、远端 sender 命令参数和
   shell escaping；端口/地址校验。
8. `crates/qsync/tests/e2e/`：扩展 fake SSH 支持 `-R` 和远端命令，补
   receive 的 fake SSH e2e。
9. 已同步 `docs/user-guide.md`、`docs/v0.1-implementation-spec.md` 的
   CLI/协议/验收与 `docs/README.md` 状态；本设计文档保留设计与边界。

### 9.7 测试与验收

- 单元测试：CLI 参数解析/非法组合、远端 sender 命令 escaping、反向转发
  命令、端口重试逻辑、`dest_path`/`overwrite` 覆盖、`Ready.tcp_port` 语义。
- fake SSH e2e：正常传输、断点续传、`kill -9` 本地/远端进程后重跑、
  目标已存在拒绝、`--overwrite` 重置、源文件变化、远端源缺失、远端
  qsync 不存在、`AllowTcpForwarding` 拒绝、远端转发端口冲突重试、
  `parallel` 多条连接、stdout 不混入非 JSON 控制数据。
- 真实 OpenSSH：1 GiB 传输、kill -9 续传、SSH config 别名和
  `ProxyJump`、错误提示和进程清理；性能仅记录基线，不设高性能门槛。
- 回归：`qsync send` 直连/`--data-path ssh`/QUIC、`qsync server --stdio`
  和常驻 server 行为不变；fmt/clippy/workspace 测试和静态 musl 构建通过。

### 9.8 设计复查结论（2026-12-30）

- 数据不进入 SSH stdio：控制在 SSH stdio，数据仍走独立 TCP 帧并经
  `-R` 转发，避免协议多路复用和对 `qsync-core` 的改造。
- 本地 listener 必须先绑定才能得到 L 并传给 `ssh -R`，因此
  `run_transport_session` 的绑定与发送 `Ready` 需要拆分；这是对
  `server.rs` 唯一的结构性调整。
- 远端 `FileInfo` 的落盘路径和覆盖标志不可信：接收端用固定占位
  `dest_path` 接收并强制替换为本地目标与本地 `--overwrite`，本地路径不
  发送给源端；这同时避免非 UTF-8 路径进入 String 协议字段。
- sender-stdio 的 stdout 严格保留给 JSON Lines 控制；v1 不提供
  `--blake3`，现有其他进度/统计输出均在 stderr。
- `Ready.tcp_port` 保持本地监听端口 L 的真实语义；数据实际连接地址通过
  隐藏 `--connect 127.0.0.1:R` 覆盖，不改协议字段。
- 远端转发端口冲突重试只允许发生在任何控制消息和 `.part`/`.meta` 创建
  之前，最多 3 次；失败后不留下 SSH 子进程或本地 listener。
- 明确与 roadmap §2.4 的无 SSH 独立 receive 分离：本设计不需要新增
  控制面鉴权、独立监听协议或协议版本。

### 9.9 验证记录

2026-12-30 fake SSH 自动化（`crates/qsync/tests/e2e/`，当时 44 项 e2e 全部通过）：

- 正常接收：5 MiB+ 数据 SHA 一致、无 `.part`/`.meta` 残留、stdout 为空、
  SSH 日志包含 `-R 127.0.0.1:`、隐藏 `sender --stdio` 和 `--connect`。
- 断点续传：已有部分 `.part`/`.meta` 复用，完成 SHA 一致、无残留。
- 本地目标已存在时拒绝，`--overwrite` 只按本地标志覆盖并成功。
- 远端 `AllowTcpForwarding` 拒绝：3 次尝试后返回退出码 4、错误包含
  `AllowTcpForwarding`，无 dest、无残留进程。
- 远端转发端口冲突：首次 SSH 失败后更换端口重试成功。
- 远端源缺失：远端 sender 通过控制 `Error` 返回失败，不重试、不生成目标。

2026-12-30 真实 OpenSSH 容器验证（不记录部署环境细节）：

- 128 MiB 传输：使用静态 musl release 二进制，`rc=0`，源/目标 SHA-256
  一致，stdout 为空，无 sidecar 残留（约 102.8 MiB/s，仅单次功能记录）；
  日志确认 `Ready`、`FileInfo`、数据阶段和最终提交路径。
- 512 MiB 传输中 kill -9 接收端后重跑（调试构建）：`rc=0`，SHA-256 一致，
  续传复用 4 chunks，无 sidecar 残留。
- 源端 sshd `AllowTcpForwarding=no`（调试构建）：`rc=4`，错误包含
  `remote port forwarding failed` 和 `AllowTcpForwarding` 提示；3 次尝试后
  无目标文件，无遗留 qsync/ssh 进程。
- 尚未验证：跨机真实网络、`ProxyJump`、1 GiB 以上吞吐基准、远端 sender
  kill -9；SSH config 别名（`HostName`/`Port`/`User`/`IdentityFile`）已在
  容器验证中覆盖。
- 回归：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D
  warnings`、`cargo test --workspace` 和静态 musl release 构建通过；synthetic
  fake SSH 不覆盖真实 packet loss/长连接，仍需按目标环境验证。


### 9.10 阶段 1 数据通路扩展（2027-01-02）

在保持默认 `--data-path ssh` 行为不变的前提下，`qsync receive` 增加：

- **CLI/参数**：`--data-path ssh|direct|auto`（默认 `ssh`）、
  `--protocol auto|tcp|quic`（默认 `auto`）、`--quic-connections`、
  `--quic-udp-buffer`、`--tcp-socket-buffer`、`--port-range`、
  `--data-bind`、`--data-host`。`--data-bind`/`--data-host` 仅用于
  direct/auto；`--protocol quic` 只走直连，与 ssh 路径互斥；隐藏
  `sender --stdio` 增加对应参数并允许 `--connect` 缺省（direct 模式）。
- **直连反向路径**：接收端按 `--data-bind`（默认双栈通配）和
  `--port-range` 绑定 TCP/QUIC listener，Ready 携带 `tcp_port`/`quic`；
  源端 sender 通过 `--data-host`，未设置时从 `SSH_CONNECTION` 客户端 IP
  取得接收端地址，反向建立 `parallel` 条 TCP 或 QUIC 连接。direct 模式
  SSH 命令不传 `-R`、不要求 `AllowTcpForwarding`。
- **auto 回退**：SSH 命令保留 `-R` 但省略 `ExitOnForwardFailure=yes`，
  使转发失败时直连仍可成功；源端 sender 沿用 `qsync send` 语义——零条
  直连连接成功才回退 `--connect 127.0.0.1:R`，部分直连成功后失败直接
  报错不混用。反向转发端口冲突重试仍只在未收到控制消息前最多 3 次。
- **共享连接栈**：源端隐藏 sender 复用 `client/transport.rs` 的直连 TCP
  `connect_streams`（`flow_balance`、BBR、socket buffer）、QUIC
  `connect/connect_more/probe`、`auto` 协议选择和内存预算校验；接收端复用
  `QuicServer`（新增 `bind_on` 指定绑定地址）、TCP listener、`ProbeAccept`、
  `--write-mode`、Receiver 和 meta v2，不复制缩水协议实现。
- **安全**：默认 ssh 路径语义不变；direct/auto 默认监听双栈通配、直连 TCP
  明文、QUIC 证书 pin；token 与本地 `dest_path`/`overwrite` 覆盖不变。

2027-01-02 验证记录：单元测试覆盖新 CLI/参数校验、`SSH_CONNECTION`
IPv4/IPv6 解析、SSH 命令与远端 sender 参数；fake SSH e2e 新增并覆盖
direct TCP（`--data-host`/`--tcp-socket-buffer`/禁用 remote forwarding）、
direct QUIC 多连接（`--data-bind`/`--quic-connections`）、direct
`--protocol auto`、direct 失败不重试、direct 续传、`SSH_CONNECTION`
地址、auto 回退反向隧道、auto 转发被禁但直连成功、direct `--port-range`；
原有 ssh 单隧道测试保持通过。fmt/clippy/workspace 测试通过；真实 OpenSSH、
50GE 实机性能回归待执行，阶段 2 固定反向 SSH 多承载见 §9.11。

### 9.11 阶段 2 固定反向 SSH 多承载（2027-01-02）

- **CLI**：`qsync receive --ssh-carriers auto|1|2|3`（默认 `auto`）；
  `auto = min(3, parallel)`，显式 N 要求 `N <= parallel`，否则参数错误
  （退出码 2）；仅 `--data-path ssh` 与 `auto` 的 SSH 回退路径使用，
  `--data-path direct` 或 QUIC-only 路径不创建反向承载。
- **承载**：承载 1 复用主 SSH 控制 stdio 与 `-R 127.0.0.1:R1:...:L`；
  承载 2/3 是接收端启动的独立 `ssh -N -R 127.0.0.1:Ri:...:L`，复用
  同一 `--ssh` 配置/ProxyJump，带 `BatchMode=yes`、ServerAlive、
  `Compression=no`、`ExitOnForwardFailure=yes` 和 Linux
  `PR_SET_PDEATHSIG`，源端各自产生独立 `sshd-session`。额外承载启动后
  等待 300 ms 稳定窗口，提前退出按端口冲突最多重试 3 次，仍失败则降级到
  已建立承载（至少保留主承载 1）。远端端口在全部承载间互不重复。
- **流分配**：主 SSH 启动的隐藏 sender 接收重复 `--connect 127.0.0.1:Ri`
  端点；`parallel` 条 TCP 流按 `i % N` 轮询连接，连接总数仍为 `parallel`，
  进入同一本地 listener 和现有帧/token/ACK/checkpoint/meta v2 状态机。
  `auto` 预建固定承载池，直连成功时不走隧道，结束时统一清理。
- **边界与验证**：不改 `qsync-core`、帧格式、控制协议 v3、checkpoint/meta
  或续传语义；`--ssh-carriers 1` 保持阶段 1 单隧道命令与行为，多承载需要
  两端升级到本版本。fake SSH e2e 覆盖旧单隧道、`auto` 裁剪与上限 3、
  5 流 2/2/1 轮询分布、显式 N>parallel 参数错误、额外承载失败降级、
  端口冲突重试、`auto` 回退/直连成功、错误路径清理和 kill -9 多承载续传；
  当时 fmt/clippy/workspace 283 项测试通过（e2e 68 项）。真实 1 Gbps/多千兆
  吞吐验证与 50GE 直连实机回归待执行。复查确认无阻塞性问题；额外承载
  启动采用 300 ms 稳定检查，窗口后承载退出不做运行时替换，数据连接失败
  后重跑同一命令按现有 `.part`/`.meta` 续传。

## 10. qsync send：多 SSH 隧道支持（已实现，2027-01-02）

- **状态**：方案记录、复查并实现（2027-01-02）。用户确认
  `--ssh-carriers` 默认 `auto = min(3, parallel)`，主隧道启动失败重试
  次数统一为 3 次；`receive` 抽取公共承载层后行为不变。`qsync send` 在
  `--data-path ssh` 或 `auto` 的 SSH 回退路径使用固定最多 3 条独立
  `ssh -N -L` 隧道，`--ssh-carriers 1` 保持单隧道兼容行为。
- **目标**：让 SSH push 路径（`qsync send`）也能使用固定最多 3 条独立
  `ssh -N -L` 数据隧道，把 `parallel` 条数据 TCP 流按 `i % N` 轮询分配到
  多条隧道，缓解单个 `sshd-session` 单核瓶颈，同时保持协议、恢复语义和
  直连优先策略不变。
- **非目标**：QUIC/UDP 经 SSH 隧道、修改控制协议 v3、动态纳管/运行时
  替换隧道、自动重连、运行时按吞吐增益增删隧道、新的传输协议或
  `qsync-core` 数据面改造。

### 10.1 方案结论与拆分原则

**结论**：给 `send` 增加多 SSH 隧道是可行的，改动集中在 `crates/qsync`；
不改 `qsync-core`、控制协议 v3、56 B 帧、BLAKE3、server、隐藏
`sender --stdio`、checkpoint/meta 或续传语义。

建议先做一次 `receive` 的**无行为变化小范围重构**，抽出 SSH 承载的公共
进程/端点管理，再接 `send`；不建议一开始就把 `receive` 的多连接规划整体
抽象成同时服务两个方向的通用框架。两端的关键差异：

| 维度 | `qsync receive`（已有） | `qsync send`（本方案） |
|---|---|---|
| 方向与 SSH 参数 | `-R` 反向转发到本地 listener | `-L` 本地转发到远端 server 数据端口 |
| 端口可知时机 | 本地 listener 先绑定，端口 L 在启动 SSH 前已知 | 远端数据端口 `ready.tcp_port` 在控制通道收到 `Ready` 后才知道 |
| 主控制 SSH | 同时承载控制 stdio 和承载 1 的 `-R` | 运行 `server --stdio`，**不承载数据隧道**；N 条 `ssh -N -L` 都是在 `Ready` 后启动的独立隧道 |
| 端点归属 | 接收端分配远端转发端口 Ri，通过重复 `--connect` 传给远端 sender | 发送端分配本地转发端口 Li，本端数据流直接连接 Li；不需要改远端命令或协议 |
| `auto` 生命周期 | 可预先建立固定承载池，直连成功时不用隧道并在结束清理 | 直连成功后不启动任何隧道；仅在零条直连成功回退 SSH 时启动 N 条隧道 |

因此共享层只覆盖“承载进程生命周期 + 端点连接管理”，`-R` 的远端端口规划、
重复 `--connect` 参数与主控制 SSH 复用仍留在 `receive`；`-L` 的本地端口
规划、`Ready.tcp_port` 衔接和延迟启动留在 `send`。

### 10.2 CLI 与参数语义

拟新增 `qsync send` 参数：

```text
--ssh-carriers auto|1|2|3
```

- 复用 `cli.rs` 已有的 `SshCarriers` 枚举和 `parse_ssh_carriers` 解析器，
  固定上限仍为 3。
- 显式 `N` 必须满足 `N <= --parallel`，否则返回参数错误（退出码 2）。
  具体语义与 `receive` 对齐：`ssh` 与 `auto` 的 SSH 回退路径有效，`direct`
  和 `socks5` 路径不创建隧道（有效承载数为 0）；`--protocol quic` 与
  `--data-path ssh` 仍为参数错误，`auto` 选中 QUIC 时不回退隧道。
- **默认值**：采用与 `receive` 对称的 `auto = min(3, parallel)`；`--parallel`
  为 1 时仍只启动 1 条隧道，显式 `1` 保持单隧道兼容行为，显式 `2`/`3`
  固定隧道数。
- 对 `send`，`--ssh-carriers N` 表示启动 **N 条独立数据隧道进程**
  `ssh -N -L`；控制 SSH（运行 `server --stdio`）不计入 N，也不承担数据
  转发。`--ssh-carriers 1` 必须保持当前单隧道命令、行为、日志线索和清理
  语义。
- 适用于一次性 `server --stdio` 和 `--server-socket` 常驻 server 的 SSH
  TCP 数据路径（持久 server 启动参数限制不变）；QUIC 仍不走 SSH。
- `--parallel` 仍表示数据 TCP 流总数，不因承载数变化；`--connect-timeout`
  仍控制单次直连/隧道本地连接尝试的超时；本地隧道端口使用 loopback
  临时端口，不新增公开端口段参数。

### 10.3 执行流程与边界

1. 控制通道启动并收到 `Ready`，取得 `tcp_port`；完成 `Config` 握手。
   若续传 bitmap 已完成、无需发送数据，则不启动任何数据隧道。
2. `--data-path ssh`：启动 N 条独立
   `ssh -N -L 127.0.0.1:Li:127.0.0.1:<ready.tcp_port>`（公共选项与 §5.1
   一致：`BatchMode=yes`、`ServerAliveInterval=15`、
   `ServerAliveCountMax=4`、`Compression=no`、
   `ExitOnForwardFailure=yes`，Linux 设置 `PR_SET_PDEATHSIG`）。
3. `--data-path auto`：先保持现有直连逻辑；直连成功不启动隧道进程；仅在
   零条直连连接建立成功时启动 N 条隧道；部分直连连接成功后又失败时仍直接
   报错，不混用直连和隧道。
4. 隧道启动与降级：每条隧道使用互不重复的本地端口 Li；启动后做 300 ms
   稳定检查，提前退出按端口/本地监听冲突处理，最多重试 3 次并更换新 Li；
   额外隧道仍失败时降级到已建立隧道（至少保留主隧道；若主隧道也失败则
   返回隧道错误）。降级只发生在尚未建立任何数据连接之前。
5. **不使用探测连接判断就绪**：远端 server 按 `parallel` 接收真实数据
   连接，额外探测连接会被当作数据连接。沿用现有 connect 阶段对本地转发
   端口的短间隔 `ConnectionRefused` 重试，并检查隧道子进程是否提前退出；
   每个真实连接成功即占用一条数据流。
6. 把 `parallel` 条数据流按 `i % established_N` 轮询连接到各 Li 的本地
   端口；每条流各自完成 token 校验、帧协议、ACK、checkpoint 和续传流程。
   接收端仍只有一个数据监听端口，接受来自多条隧道的 TCP 连接，不改变
   server 的 `parallel` 接收逻辑。
7. 运行中边界与 `receive` 多承载一致：300 ms 检查只是启动探测，窗口之后
   或传输过程中隧道退出时不做动态替换或重新分配流；对应数据连接失败并
   返回错误，重跑同一命令按现有 `.part`/`.meta` 续传。部分流已建立后
   不再降级重排，避免混合状态。
8. 错误与清理：SSH 进程无法启动归为 `QsyncError::Ssh`（退出码 3），数据
   连接/隧道退出归为 `QsyncError::DataConnection`（退出码 4），错误文本
   保留 `SSH data tunnel` 和 `AllowTcpForwarding` 排查线索，并在日志中
   记录承载序号、本地端口和失败原因。所有隧道由 RAII `Drop` 执行
   kill + wait；正常完成、错误返回和提前取消都不能遗留 `ssh -N` 进程。

### 10.4 共享重构与代码改动（已实现）

已抽出公共模块 `crates/qsync/src/ssh_carriers.rs`（在 `main.rs` 注册）并
接入 `send`：

1. `crates/qsync/src/cli.rs`
   - 复用 `SshCarriers`/`parse_ssh_carriers`，在 `SendArgs` 增加
     `ssh_carriers`；
   - 承载数校验/解析集中在 `ssh_carriers::resolve_ssh_carrier_count`
     （显式 N 范围、`N <= parallel`），避免 `send`/`receive` 规则漂移。
2. 新增 `crates/qsync/src/ssh_carriers.rs`
   - 通用 `SshCarrier` 承载子进程结构（child、端点端口、`poll_exit`/
     `wait_startup`、异常 `Drop` kill + wait、`PR_SET_PDEATHSIG`）；
   - 统一 SSH 选项、启动 300 ms 稳定检查、失败最多 3 次重试、额外承载
     失败降级、本地端口去重分配（`start_local_tunnels`）；
   - 多端点轮询连接辅助：`connect_local_tunnel_streams`（本地 `-L` 隧道）
     和 `connect_loopback_streams`（receive 的本地 `--connect` 端点）+
     `TunnelConnectFailure`；
   - 常量集中：`MAX_SSH_CARRIERS = 3`、`CARRIER_STARTUP_ATTEMPTS = 3`、
     `CARRIER_STARTUP_GRACE = 300 ms`、`CARRIER_POLL_INTERVAL = 20 ms`、
     `TUNNEL_CONNECT_RETRY = 50 ms`。
3. `crates/qsync/src/ssh.rs`
   - 保留 `tunnel_command`（本地 `-L`）、`reverse_carrier_command`
     （反向 `-R`）等命令构造，复用同一组基础 SSH 选项；
   - 移除旧的 `SshTunnel`，由共享 `SshCarrier` 替代；`--ssh-carriers 1`
     的命令参数与旧单隧道一致。
4. `crates/qsync/src/receive.rs`
   - 用共享 `SshCarrier`、`CARRIER_STARTUP_ATTEMPTS`/
     `CARRIER_STARTUP_GRACE` 和 `resolve_ssh_carrier_count` 替换
     `ReverseCarrier`、`start_extra_carriers`、`wait_extra_carrier_startup`
     等实现；
   - 保留 `-R` 远端端口分配、重复 `--connect` 生成、主控制 SSH 承载 1、
     `auto` 固定承载池和现有失败语义；
   - 重构后现有 receive 单元/e2e 行为与错误文本保持不变并通过回归。
5. `crates/qsync/src/client/transport.rs`
   - `connect_tcp_for_path`/`start_tunnel_and_connect` 从单个 `SshTunnel`
     改为 `Vec<SshCarrier>` 承载池：`DataPath::Ssh` 启动 N 条，
     `DataPath::Auto` 仅在回退时启动；保留直连、SOCKS5、QUIC 路径不变；
   - `connect_local_tunnel_streams` 接收多个本地端点并按 `i % N` 轮询连接，
     保留本地端口连接重试、隧道进程退出检测和 `TUNNEL_CONNECT_RETRY`；
   - `connect_loopback_streams`/`TunnelConnectFailure` 迁入共享模块，保持
     空端点返回 `QsyncError::Config`、已建立流计数和错误分类不变；
   - `annotate_tunnel_error` 按承载池是否存在补充提示，确保错误码和现有
     错误线索兼容；
   - 本地端口分配使用已用端口集合去重，避免多条隧道并发启动时复用同一 `Li`。
6. 不改动：`qsync-core`、`server.rs`、`session.rs` 控制协议、隐藏
   `sender --stdio`、`receive` 的 CLI/协议语义、checkpoint/meta。

### 10.5 实施步骤与验收

**按两步实施（已完成）：**

1. **第一步（准备重构）**：抽取 `ssh_carriers` 公共层并让 `receive` 接入；
   保持行为、命令参数、错误文本和现有测试不变；运行
   `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --
   -D warnings`、`cargo test --workspace`（含 e2e）全部通过。
2. **第二步（send 多隧道）**：实现 `SendArgs` 参数、多条 `ssh -N -L`
   启动/降级/清理和流轮询分配；扩展 fake SSH e2e 与单元测试；同步文档并
   跑全量检查。

**验收条件：**

- `--ssh-carriers 1` 保持现有单隧道行为，只启动 1 条数据隧道，不引入额外
  SSH 进程。
- 显式 `--ssh-carriers N`（2/3）和默认 `auto = min(3, parallel)` 在
  `parallel >= N` 时启动 N 条独立隧道；`parallel` 条流按 `i % N` 轮询，
  接收端仍只监听一个数据端口并完成同一 `.part`/`.meta` 流程。
- 额外隧道启动失败降级到已建立隧道（至少保留主隧道），端口冲突更换新本地
  端口重试；`N > parallel` 返回参数错误；`auto` 直连成功不启动任何隧道，
  直连零成功回退时启动多隧道；部分直连成功后失败不混用隧道。
- 错误/完成/取消路径无残留 `ssh -N` 进程；SSH 数据隧道错误提示保留
  `SSH data tunnel`/`AllowTcpForwarding` 线索；kill -9 后重跑按
  `.part`/`.meta` 续传。
- 现有 `qsync send` 直连 TCP/QUIC、SOCKS5、`--data-path auto/direct/ssh`、
  `qsync server --stdio`、常驻 server 和 `qsync receive` 全部回归通过；
  真实 OpenSSH 多隧道传输、清理和 kill -9 续传通过（吞吐基准按目标网络
  另测，不作为功能阻断）。
- 已同步文档：`docs/ssh-data-channel.md`（实现记录与验证）、
  `docs/user-guide.md`（参数与使用边界）、`docs/v0.1-implementation-spec.md`
  （CLI/行为）、`docs/roadmap.md`、`docs/README.md` 和 `AGENTS.md` 的
  SSH 边界说明。

2027-01-02 实现验证：

- 公共 `ssh_carriers` 抽取并接入 `receive`；现有 receive 单元/e2e 全部回归
  通过，行为、命令参数和错误文本保持兼容。
- `send` 已实现 `--ssh-carriers auto|1|2|3`（默认 `auto`）、N 条独立
  `ssh -N -L`、本地端口去重、300 ms 启动检查、主/额外隧道统一最多 3 次
  重试、额外隧道失败降级、`parallel` 条流 `i % N` 轮询和 RAII/
  `PR_SET_PDEATHSIG` 清理。
- fake SSH e2e 新增 8 项覆盖：单隧道兼容、3 承载 5 流 2/2/1 分布、主隧道
  端口冲突重试、额外隧道端口冲突重试、额外隧道持续失败降级、N>parallel
  参数错误、多隧道已有状态续传和 kill -9 续传；更新默认多隧道下的旧 send
  e2e 断言。当时全量 `cargo test --workspace` 295 项（qsync e2e 76 项）通过，
  `cargo fmt --all -- --check` 和 `cargo clippy --workspace --all-targets --
  -D warnings` 通过。
- 真实 OpenSSH 多隧道传输、清理、kill -9 续传及 1 Gbps/多千兆吞吐实机
  验证待执行（本次仅 fake SSH 自动化与单元测试）。

### 10.6 复查结论与确认结果（2027-01-02）

复查（2027-01-02）：

- **无阻塞性功能问题**：`send` 的远端数据端口在 `Ready` 后才可知，因此
  主控制 SSH 不应承担第一条 `-L` 承载；N 条独立 `ssh -N -L` 在
  `Ready`/`Config` 后启动，所有隧道转发到同一远端 server 数据端口，
  不需要修改协议、server 或隐藏 sender。
- **共享边界合理**：先抽取承载进程/端点管理，再保留 `-R`/`-L` 各自规划；
  不应把 `receive` 的预建固定池、远端端口规划和重复 `--connect` 强加到
  `send`，也不应让 `send` 的延迟回退逻辑影响 `receive` 现状。
- **已纳入方案的边界**：不使用探测连接；`auto` 直连成功后不启动隧道；
  降级只发生在建立数据流前；窗口后或传输中隧道退出不动态替换/重排，重跑
  续传；本地端口 Li 需去重并重试；错误线索和 RAII/PDEATHSIG 清理保持不
  变；`--ssh-carriers 1` 保持单隧道兼容。
- **用户确认并已实现的两项**：
  1. `send --ssh-carriers` 默认值采用 `auto = min(3, parallel)`；
  2. 主隧道与额外隧道启动失败重试次数统一为 3 次（共享
     `CARRIER_STARTUP_ATTEMPTS`；仅失败路径变化）。
- 已按 §10.5 两步实施并完成自动化验证；真实 OpenSSH 多隧道实机验证待执行。
- **实现复查（2027-01-02）**：浅层复查 `send` 多隧道、公共
  `ssh_carriers` 抽取和 `receive` 接入，未发现阻塞性问题；确认
  `--ssh-carriers` 默认/显式校验与生效路径、`--ssh-carriers 1` 兼容、
  `Ready`/`Config` 后启动、`auto` 仅回退时建隧道、本地端口去重、启动
  最多 3 次尝试与额外隧道降级、`i % N` 流分配、错误线索和 RAII/
  `PR_SET_PDEATHSIG` 清理均符合方案；已知边界仍为启动窗口后或传输中
  隧道退出不动态替换/重排，重跑按 `.part`/`.meta` 续传。
