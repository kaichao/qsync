# qsync receive 数据通路自适应优化设计

- **状态**：设计复查（2027-01-02）；**阶段 1 已实现（2027-01-02）**；
  **阶段 2 固定最多 3 条独立反向 SSH 承载已实现（2027-01-02）**，不做
  运行时增益探测/弹性加流；阶段 3（观测/全量回归）待执行。默认
  `--data-path ssh` 仍保持 loopback + SSH 加密语义；`--ssh-carriers auto`
  按 `min(3, parallel)` 自动选择固定承载数。
- **目标**：让 `qsync receive` 在千兆/多千兆受限网络和 50GE 高性能网络下
  都能接近相应环境的上限；方案保持通用，不依赖具体主机名、网卡或部署环境。
- **基线实现**：原 `qsync receive` 是仅有单条 SSH `-R` 反向隧道、仅 TCP、
  仅 loopback 的最小保底实现（[ssh-data-channel.md](ssh-data-channel.md) §9）；
  阶段 1 已加入直连/QUIC/auto 数据通路与共享 send 连接栈。

## 1. 问题与实测依据

2027-01-02 在当前跨机场景（h12 拉取 p419-n0 上的 8 TB 文件）观测到：

- `qsync receive` 速率约 `103–106 MiB/s`，历史日志最高约
  `111.4 MiB/s`，平均约 `99–101 MiB/s`。
- 源端 p419-n0 的 `qsync sender` 8 个 worker 合计约 30% 单核，CPU 不紧张；
  但承载 `-R` 反向转发的单个 `sshd-session` 为单线程，持续占满 100%
  单核；发送端本地转发 socket 长期积压，说明瓶颈是该 sshd 进程。
- 源端竞争任务清理后速率不变，进一步确认这个单核上限；h12 侧 CPU 很低，
  目标 NFS 写入约 105 MB/s 且 `nfsiostat` 写队列偏高，可能是下一层上限。
- 此前部署的 checkpoint/meta v2 只改变接收端 `.meta` 持久化方式，不改变
  数据帧、协议或发送端数据面；`--bw-limit` 未设置时不参与，因此不能用
  meta v2 解释吞吐差异。

50GE 侧已有基线来自 `qsync send` 路径（见
[50GE 报告](../experiments/reports/m9-hb-50ge.md)）：TCP 多连接配合
`flow_balance` 在 32 GiB tmpfs 上约 `5.2 GiB/s`，QUIC N=8 约
`2.1 GiB/s`。阶段 1 之前 `qsync receive` 仅有单条 loopback SSH 隧道，
不支持这些能力；阶段 1 已补齐直连/QUIC 参数与共享连接栈，详见 §9。
反向 SSH 多承载（最多 3 条）仍不足以承担 10GE/50GE，后者必须使用直连
数据面。

## 2. 目标与非目标

### 2.1 目标

1. **千兆/多千兆受限网络**：源端无法直连接收端、只能反向 SSH 时，
   允许 `qsync receive` 使用最多 3 条独立反向 SSH 数据隧道，突破单个
   `sshd` 单线程上限；1 Gbps 通常 2 条即可，3 条覆盖约 2.5 Gbps 级别的
   多千兆场景（上限以实测 CPU/链路/存储为准）。
2. **50GE 高性能网络**：直连可达时，`qsync receive` 复用现有
   `qsync send` 的直连 TCP/QUIC、`flow_balance`、`--tcp-socket-buffer`、
   `--write-mode direct`、显式高 BDP 参数等能力，不因 receive 角色缺少
   50GE 路径。
3. **通用且有上限**：数据路径按显式模式/直连可达性选择；反向 SSH 承载数
   按 `--ssh-carriers auto|1|2|3` 固定选择（`auto` 取 `min(3, parallel)`），
   不写死主机/环境参数，不做运行时按吞吐增益增减承载。

### 2.2 非目标

- 不通过多 SSH 隧道冲击 10GE/50GE 线速：单条 SSH `-R` 约
  `100 MiB/s`，几十条 `sshd` 不可接受；10GE/50GE 必须走直连数据面。
- 不做 NAT 穿透、UDP 打洞、外部中继或 SOCKS5 receive。
- 不把数据混入 SSH stdio，不改变 56 B 帧、BLAKE3、checkpoint/续传和
  `.part`/`.meta` 语义。
- 不做目录/多文件、常驻 receive、通用自动并行度探测或运行时的
  parallel/chunk/checkpoint 自动调参；不实现弹性数据流/动态 accept
  核心改造，不按运行时吞吐增益动态增删 SSH 承载，也不扩展控制协议做
  运行中承载协商。
- 不引入插件框架；只保留必要的承载类型和一套共享连接栈。

## 3. 关于“最多 3 条反向隧道”的结论

**这个理解合适，但要区分两个边界：**

- **3 条是反向 SSH 数据承载的固定上限**，用于避免单 `sshd` 单核成为
  瓶颈。按单条约 `100–105 MiB/s` 估算：
  - 1 Gbps（约 `119 MiB/s` 有效载荷上限）：2 条足够覆盖；
  - 多千兆（如 2.5GbE 约 `298 MiB/s`）：3 条理论上可达约
    `300–315 MiB/s`，需要 CPU、网络和目标存储共同支撑；
  - 超过 3 条不再扩容；高于约 2.5 Gbps 或 10GE/50GE 场景必须依赖直连
    数据面，而不是继续加 SSH 隧道。
- **3 条不是总性能上限**。直连路径使用 `parallel` 条 TCP 流、QUIC
  多连接以及现有 50GE 优化，不受 3 条反向隧道限制。

每条反向承载必须是独立 SSH 连接（各自在源端产生独立 `sshd-session`），
同一条 SSH 连接上增加 `-R` 端口或 `direct-tcpip` channel 仍然共享同一个
`sshd` 单线程，无法解决 CPU 瓶颈。

## 4. 数据路径选择：直连优先，失败回退反向 SSH

为 `qsync receive` 增加显式数据路径模式（名称可按 CLI 评审微调）：

```text
--data-path ssh|direct|auto
```

- **`ssh`**：默认数据路径，使用反向 SSH 数据隧道；承载数由
  `--ssh-carriers`（默认 `auto = min(3, parallel)`）固定决定，显式
  `--ssh-carriers 1` 保持阶段 1 单隧道行为，安全语义和兼容性不变。
- **`direct`**：接收端监听可达数据地址，源端隐藏 sender 直接反向连接
  接收端；失败不自动回退。
- **`auto`**：优先尝试直连；遵循现有 `qsync send --data-path auto`
  的语义——**零条直连连接成功才回退**反向 SSH；只要有部分直连成功，
  不混用隧道，直接报错。回退到反向 SSH 时使用第 5 节的多承载策略。

### 4.1 直连反向连接

- 接收端（server 角色）绑定数据监听，direct/auto 默认监听双栈通配，
  可用 `--data-bind`/`--port-range` 配置；ssh 路径保持 loopback，显式开启
  直连时才监听可达接口并暴露端口范围。
- 源端隐藏 sender（client 角色）通过 `SSH_CONNECTION` 可见的接收端
  源地址，或接收端显式 advertise 的候选地址，反向连接接收端数据端口；
  候选地址不可达时按 `--connect-timeout` 失败并回退。
- token 校验、固定占位 `dest_path`/`overwrite` 由本地覆盖等安全规则不变；
  直连 TCP 明文与现有 `qsync send --data-path direct` 模型一致。需要强制
  加密或不想暴露监听端口时使用 `--data-path ssh` 或 `--protocol quic`。
- 直连需要接收端防火墙放行数据端口范围、源端允许访问；不可达时
  `auto` 回退反向 SSH，行为与当前受限网络一致。

### 4.2 直连 QUIC 与协议选择

- 接收端复用现有 `qsync server` 的 QUIC endpoint、自签证书和
  `Ready.quic` 字段；远端 sender 复用现有 QUIC client 连接/证书 pin。
  QUIC 只走直连，不经 SSH 隧道。
- `--protocol auto|tcp|quic` 的现有选择规则在远端 sender 侧复用：
  本机 BBR 可用优先 TCP，否则按 QUIC 握手 RTT/丢包探测；探测失败按现有
  规则回退 TCP；证书错误不降级。
- 直连 UDP 被防火墙阻断或接收端无公网/可达地址时，`auto` 回退到直连
  TCP/反向 SSH 的 TCP 路径，不尝试 QUIC over SSH。

## 5. 反向 SSH 多承载（固定上限 3）

### 5.1 承载数量与 CLI

新增 `qsync receive --ssh-carriers auto|1|2|3`（默认 `auto`）：

- `auto`：固定使用 `min(3, parallel)` 条反向 SSH 数据承载；`parallel`
  小于 3 时不超过可用数据流数。
- 显式 `1`/`2`/`3`：固定使用对应条数，要求 `N <= parallel`，否则按参数
  错误返回；显式 `1` 保持阶段 1 的单隧道行为。
- 仅对 `--data-path ssh` 和 `--data-path auto` 的 SSH 回退路径生效；
  `--data-path direct` 不创建反向 SSH 数据承载。
- **不做运行时按吞吐增益扩容/缩容**：承载数在启动时固定，达到上限 3 后
  不再增加。超过约 2.5 Gbps 或 10GE/50GE 场景使用直连数据面。

### 5.2 承载结构与数据流分配

```text
接收端                                    源端
  qsync receive 控制会话 ── SSH stdio ──▶ qsync sender --stdio
  本地数据监听 L ◀── SSH -R (承载 1) ─── 转发端口 R1
  本地数据监听 L ◀── SSH -R (承载 2) ─── 转发端口 R2   （N>=2）
  本地数据监听 L ◀── SSH -R (承载 3) ─── 转发端口 R3   （N=3）
```

- 承载 1 复用主 SSH 连接的控制 stdio 与 `-R 127.0.0.1:R1:127.0.0.1:L`；
  承载 2/3 由接收端额外启动独立 SSH 连接，只运行
  `ssh -N -R 127.0.0.1:Ri:127.0.0.1:L`，在源端各自产生独立
  `sshd-session`/CPU 实例。所有承载复用现有 `--ssh` 配置、免密和
  `ProxyJump`，数据监听仍只绑 loopback。
- 隐藏 `sender --stdio` 接受多个 `--connect 127.0.0.1:Ri` 端点，将
  `parallel` 条 TCP 数据连接按轮询方式分配到 N 个端点（第 i 条连接使用
  端点 `i % N`）。连接总数仍为 `parallel`，所有流进入同一个接收端
  listener，复用现有帧、token、ACK、checkpoint、meta v2 和续传状态机。
- `--data-path auto` 需要回退 SSH 时使用同一固定承载池，因此接收端在
  direct/auto 启动时可预先建立 N 条反向隧道；直连成功时数据不走这些
  SSH 转发，传输结束统一清理。`qsync send`/QUIC 直连路径不受影响。
- 承载 2/3 使用 `BatchMode=yes`、`ServerAliveInterval=15`、
  `ServerAliveCountMax=4`、`Compression=no`、`ExitOnForwardFailure=yes`
  和 Linux `PR_SET_PDEATHSIG`；启动后等待 300 ms 稳定窗口确认进程未提前
  退出，随机高位端口冲突按现有逻辑最多重试 3 次，仍失败时降级到已成功
  建立的承载（至少保留承载 1）；正常完成和错误路径回收所有 SSH 子进程与
  远端转发端口，取消/父进程异常退出依赖 `PR_SET_PDEATHSIG`。
- **不改 qsync-core**：不增加动态流 API 或动态 accept，不改变帧格式、
  `parallel` 语义、控制协议 v3 或 `.meta`；全部改动集中在
  `crates/qsync`（`cli.rs`、`receive.rs`、`ssh.rs`、`client/` 隐藏
  sender 路径）及测试。

### 5.3 为什么不做运行时自适应扩容

2027-01-02 复查确认：单 `sshd` 约 `100–105 MiB/s`，1 Gbps 需要 2 条、
3 条已覆盖约 2.5 Gbps；用固定 N≤3 条独立承载即可解决单核瓶颈。若做成
运行时按增益扩容，需要 qsync-core sender 支持动态加流、receiver 支持
动态 accept、控制协议承载协商以及吞吐窗口/平台判定策略，改动面大、回归
风险高、还接近项目明确不做的运行时自适应调参。因此阶段 2 采用固定 N
方案；如后续实测证明固定 3 条不满足某类场景，再以独立实验评估自适应
策略，不预先写入产品路径。

## 6. 共享高性能数据面（50GE 的关键）

当前 `qsync send` 的直连连接建立、BBR、bond `flow_balance`、
`--tcp-socket-buffer`、QUIC 多连接和证书 pin 主要在 `client/transport.rs` 路径中；
receive 的隐藏 sender 不能复制一套缩水实现，否则 50GE 能力无法同步。

设计上抽出可复用的**连接建立/发送端传输栈**：

- 源端隐藏 `sender --stdio` 的直连模式复用同一套 TCP/QUIC 连接建立、
  `flow_balance`、BBR、socket buffer、`connect_timeout` 和并行流分配代码。
- 接收端复用现有 `qsync server` 的 TCP/QUIC 监听、证书生成、
  `--tcp-socket-buffer`、`--write-mode buffered|direct`，以及现有
  Receiver/commit 流水线和 meta v2。
- receive 直连模式透传/接收与 `send` 等价的参数：
  `--protocol`、`--quic-connections`、`--quic-udp-buffer`、
  `--tcp-socket-buffer`、`--port-range`、`--parallel`、`--chunk-size`、
  `--inflight-chunks`、`--write-mode`、`--checkpoint-bytes`/
  `--checkpoint-interval`；与 `send` 相同的参数校验和内存预算规则。
- 控制协议保持 v3 的 `Ready.tcp_port`/`Ready.quic` 语义，不新增控制面
  鉴权；阶段 2 多端点通过隐藏 CLI 重复 `--connect` 传递，不扩展控制协议
  或新增动态承载消息。

这样 50GE LAN 可直接复用已验证的 TCP `flow_balance`/多流和 QUIC 多连接
路径，50GE WAN 可显式复用现有高 BDP 调优参数和 `--write-mode direct`，
不需要为 receive 重新设计一套 50GE 优化。

## 7. 观测与参数边界

- 可选增加轻量级诊断日志：区分 `direct`、`reverse-ssh(N carriers)`、
  实际连接端点数及主要受限阶段，便于验证和排障。
- 不自动改变用户未显式设置的 `parallel`、chunk、socket buffer、
  checkpoint 或 `--ssh-carriers` 之外的承载参数；接收端已支持
  `--write-mode`，50GE 显式调优参数继续按现有用户指南透传。
- checkpoint/meta v2 和提交顺序不变；NFS 慢存储场景通过现有
  `--checkpoint-bytes`/`--checkpoint-interval` 和 meta v2 处理，不引入
  通用运行时调参。

## 8. 安全、兼容与边界

- `qsync receive` 默认仍为 `--data-path ssh`，保持 loopback + SSH 加密
  语义；`auto`/`direct` 为显式选择，文档明确直连 TCP 为明文、需放行
  接收端端口；源端/目标路径信任边界仍由本地接收端强制覆盖。
- 保留 token 校验；QUIC 直连使用现有证书 pin；不使用远端
  `FileInfo.dest_path`/`overwrite` 写入本地任意路径。
- 旧版本 sender 不支持多端点或 `--ssh-carriers` 时，需要两端升级到
  阶段 2 版本；显式 `--ssh-carriers 1` 保持阶段 1 单隧道命令与行为。
  默认 `auto` 在 `parallel>=2` 时会使用多承载；控制协议、帧和恢复语义
  不变。
- 只支持单文件和现有续传语义；源文件变化、目标已存在、`--overwrite`
  和 kill -9 恢复规则不因数据路径改变。

## 9. 分阶段实施与验收

### 阶段 1：共享连接栈与直连/50GE 能力（已实现）

- 抽出 `send` 连接建立代码供隐藏 `sender --stdio` 复用；接收端启用
  可配置监听地址、TCP/QUIC 和 socket buffer；补 `--data-path`
  `ssh|direct|auto`、`--protocol`、`--quic-*`、`--port-range`、
  `--tcp-socket-buffer` 等参数（默认 `ssh` 不变）。
- 验收：fake SSH/真实 OpenSSH 上直连成功、直连失败回退、部分直连失败
  不混用、QUIC 证书 pin/错误降级、目标覆盖与续传；50GE 测试环境对比
  `qsync send` 同参数性能，TCP/QUIC、`flow_balance`、`--write-mode direct`
  和显式高 BDP 参数均能生效，不出现功能回归。
- **实施记录（2027-01-02）**：
  - CLI：`ReceiveArgs` 新增 `--data-path ssh|direct|auto`（默认 ssh）、
    `--protocol auto|tcp|quic`（默认 auto）、`--quic-connections`、
    `--quic-udp-buffer`、`--tcp-socket-buffer`、`--port-range`、
    `--data-bind`、`--data-host`；隐藏 `sender --stdio` 同步支持多端点
    契约（可选 `--connect`、数据路径/协议/直连地址/QUIC/socket buffer/
    idle timeout 参数）。`--protocol quic` 与 ssh 路径拒绝，QUIC 参数校验
    与 send 对齐。
  - 共享连接栈：隐藏 sender 复用 `client/transport.rs` 的直连 TCP
    `connect_streams`（`flow_balance`、BBR、socket buffer）、QUIC
    `connect/connect_more/probe`、`auto` 选择和内存预算校验；接收端复用
    `QuicServer`（支持指定绑定地址 `bind_on`）、TCP 监听、`Ready.quic`、
    `ProbeAccept`、`--write-mode` 和现有 Receiver/meta v2。
  - 行为：`direct` 不传 `-R`，源端即使禁用 remote forwarding 也能直连；
    `auto` 保留反向转发作为回退但省略 `ExitOnForwardFailure=yes`，使转发
    失败时直连仍可成功，转发正常时零直连成功回退 SSH；部分直连成功后失败
    不混用；QUIC 只走直连。默认 ssh 模式保持 `ExitOnForwardFailure=yes`、
    loopback listener 与端口重试逻辑。
  - 安全：默认 `--data-path ssh` 仍为 loopback + SSH 加密；`direct`/`auto`
    显式选择后 TCP 监听按 `--data-bind`/`--port-range` 暴露（默认双栈
    通配），直连主机由 `--data-host` 或源端 `SSH_CONNECTION` 取得；token、
    本地 `dest_path`/`overwrite` 覆盖和续传语义不变。
  - 验证：单元/fake SSH e2e 覆盖直连 TCP（含转发禁用）、直连 QUIC 多连接
    （`--data-bind`）、直连 `auto` 协议、auto 回退与转发失败仍直连成功、
    `SSH_CONNECTION` 地址、直连续传、端口范围、直连失败不重试；fmt/clippy/
    workspace 测试通过。真实 OpenSSH/50GE 实机性能回归待执行。

### 阶段 2：反向 SSH 多承载（固定上限 3，已实现）

- CLI 增加 `--ssh-carriers auto|1|2|3`（默认 `auto`）：`auto` 取
  `min(3, parallel)`，显式 N 要求 `N <= parallel`；仅
  `--data-path ssh|auto` 生效。
- 接收端启动 N 条独立反向 SSH 数据承载：主 SSH 承载控制 + 承载 1，
  额外 `ssh -N -R` 承载 2/3 指向同一本地 listener；隐藏
  `sender --stdio` 接受重复 `--connect` 端点，将 `parallel` 条数据连接
  轮询分配到 N 个端点。承载 2/3 端口冲突重试、失败降级、进程清理和
  `PR_SET_PDEATHSIG` 与现有逻辑一致。
- 只改 `crates/qsync`，不改 `qsync-core` 数据流生命周期、控制协议版本、
  帧、checkpoint/meta/续传语义；直连/QUIC 50GE 路径不受影响。
- 验收：fake SSH e2e 覆盖 1/2/3 条承载（含 `--ssh-carriers 1` 旧单隧道、
  `auto` 按 `min(3, parallel)` 裁剪、显式 N 大于 `parallel` 时参数错误）、
  数据流轮询分布、上限 3、额外承载失败降级、端口冲突重试、正常/错误/
  取消路径全部 SSH 子进程清理、`kill -9` 续传；真实 1 Gbps/多千兆环境
  验证吞吐超过单 `sshd` 上限并接近链路上限；50GE 场景使用直连路径，不通过
  SSH 多承载。
- **实施记录（2027-01-02）**：
  - CLI：`ReceiveArgs` 新增 `--ssh-carriers auto|1|2|3`（默认 `auto`）；
    `auto` 解析为 `min(3, parallel)`，显式 N 大于 `parallel` 返回参数错误；
    `--data-path direct` 及 `--data-path auto --protocol quic` 不创建反向
    承载。隐藏 `sender --stdio` 的 `--connect` 改为可重复参数并逐项校验
    非零 loopback 地址。
  - 多承载：接收端先启动额外承载（承载 2/3，独立 `ssh -N -R`，复用
    `--ssh` 配置与 ProxyJump、`Compression=no`、`ExitOnForwardFailure=yes`、
    `BatchMode=yes`、ServerAlive 和 Linux `PR_SET_PDEATHSIG`），启动后等待
    300 ms 稳定窗口；进程提前退出视为失败并最多重试 3 个新端口，仍失败则
    降级到已建立承载（至少保留主 SSH 承载 1）。主 SSH 连接继续承载 stdio
    控制与首个 `-R`；全部承载远端端口在启动时互不重复。额外承载由 RAII
    包装在正常完成和错误路径 kill/wait 回收；取消依赖 Linux
    `PR_SET_PDEATHSIG`。`auto` 预建固定承载池，直连成功时数据不走隧道，
    结束时统一清理。
  - 流分配：主 SSH 启动的远端 sender 收到按承载顺序排列的重复
    `--connect 127.0.0.1:Ri`；`parallel` 条 TCP 流按 `i % N` 轮询连接，
    总连接数仍为 `parallel`，所有流进入同一接收端 listener 和现有
    Receiver/meta v2 状态机。
  - 不改 `qsync-core`、帧格式、控制协议 v3、checkpoint/meta 和续传语义；
    改动集中在 `crates/qsync` 的 `cli.rs`/`receive.rs`/`ssh.rs`/`client/`
    子模块及测试。`--verbose` 下记录实际承载数、端点和额外承载降级告警。
  - 验证：单元/fake SSH e2e 覆盖 `--ssh-carriers 1` 旧单隧道、默认
    `auto=min(3, parallel)` 与上限 3（`parallel=5` 建立 3 条）、5 流轮询
    分布 2/2/1、显式 N>parallel 参数错误、额外承载全失败降级、额外端口
    冲突重试、`auto` 回退与转发禁用直连、错误路径清理、kill -9 后多承载
    续传和已有直连路径回归；当时 fmt/clippy/workspace 283 项测试通过
    （e2e 68 项）。真实 1 Gbps/多千兆链路吞吐和 50GE 实机性能回归待执行。
  - 复查（2027-01-02）：未发现阻塞性功能问题。确认承载数在计划校验阶段
    固定并按路径归零；主/额外承载远端端口互不重复；主承载重试仅替换首个
    端点且保留已建立的额外承载；隐藏 sender 在全部端点可用时严格按
    `i % N` 轮询，`--ssh-carriers 1` 保持单端点命令。已知边界：额外承载
    启动探测使用 300 ms 稳定窗口，窗口之后或传输中承载退出不会动态替换
    或重分配流；对应数据连接会失败，重跑同一命令按 `.part`/`.meta` 续传。
    该边界属于固定承载简化方案（不做运行时扩容/重平衡），后续按实测再评估。

### 阶段 3：观测、兼容与全量回归

- 补可选承载诊断日志（实际承载数/端点/失败降级信息）和文档；回归
  `qsync send`、`server`、QUIC、常驻 server、`--bw-limit`、meta v2、
  `receive` 单隧道与多隧道路径和 smoke 构建。
- 50GE 验证目标与既有 `qsync send` 基线同口径：TCP `flow_balance`
  多连接和 QUIC 多连接相对既有 50GE 报告无系统性回退；50GE WAN 调优
  参数按现有显式配置验证；环境存储/NIC 限制单独记录，不把当前节点
  结果当成产品默认参数。

## 10. 阶段 2 实现后的固定细节

- 承载数固定为 `--ssh-carriers` 指定的 N（`auto = min(3, parallel)`），
  不做运行中扩容/缩容；`N <= parallel`，`--data-path direct` 不创建
  反向 SSH 数据承载。
- 额外反向 SSH 承载复用主 SSH 的配置与 ProxyJump；主机名/端口选择、
  错误重试和进程清理复用现有 `receive` 逻辑。额外承载启动后以 300 ms
  稳定窗口检查是否提前退出，失败最多重试 3 次后按已建立承载继续，不破坏
  主控制会话。
- 隐藏 `sender --stdio` 的 `--connect` 为可重复端点列表；
  `parallel` 条流按固定轮询 `i % N` 分配；`--connect` 仍只接受 loopback
  非零端口。
- 阶段 1 已固定：直连主机取 `--data-host`，未设置时由源端从
  `SSH_CONNECTION` 取接收端源地址；`--data-bind` 可指定监听 IP，未设置时
  直连/auto 使用双栈通配，`--port-range` 同时约束 TCP/QUIC 端口；默认 ssh
  仍保持 loopback + SSH 隧道。IPv6 候选/多地址 advertise 仍待按现场扩展。
