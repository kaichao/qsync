# 常驻 server 设计与边界（TCP / QUIC）

- **状态**：TCP 串行会话已实现并通过 fake SSH e2e 与真实 OpenSSH 跨机 10 GiB
  验证；QUIC / `both` 扩展已实现（2026-12-15），fake SSH e2e 与真实 OpenSSH
  跨机 QUIC 10 GiB 验证通过，每会话 QUIC endpoint 开销已实测；常驻模式与
  一次性 server 的完整 10GE LAN+WAN 正向对照完成（2026-12-16，吞吐无显著
  差异）；2026-12-26 在 10GE 收尾完成 v0.9.0 常驻 server 最小回归
  （11 measured + 11 warmup，与一次性差异 -2.1%～+1.8%）；node-agent
  托管待执行。
- **目标**：允许通过控制信道（免密 SSH）或外部进程启动一个常驻
  `qsync server`，串行服务多次 `qsync send`，再通过控制信道停止；不改变
  一次性 `qsync server --stdio` 的行为、控制协议和恢复语义。
- **非目标**：并发会话或排队、跨会话复用 QUIC 连接或长期持有 QUIC endpoint、
  控制面用户鉴权、配置热加载、自动重连、守护进程管理器/Web UI。

## 1. CLI 与生命周期

```text
# 前台常驻，由 node-agent / systemd / 容器直接托管
qsync server --control-socket /path/qsync.sock [--transport tcp|quic|both] [server options]

# 通过 SSH 一次启动后台常驻进程，等待 ready 后输出 pid 和 socket
qsync server --start --control-socket /path/qsync.sock [--transport tcp|quic|both] [server options]

# 通过 SSH 停止常驻进程
qsync server --stop --control-socket /path/qsync.sock

# 内部命令：把 stdin/stdout 转发到控制 socket，由 send 隔离调用
qsync server --attach --control-socket /path/qsync.sock

# 发送端复用常驻 server
qsync send src user@host:/dest --server-socket /path/qsync.sock [--protocol tcp|quic|auto]
```

- 常驻模式支持 `--transport tcp|quic|both`，默认 `tcp`。`quic` 只提供 QUIC
  数据面；`both` 每个会话同时提供 TCP 和 QUIC，供客户端探测选择。
- `--quic-connections`、`--quic-udp-buffer`（服务端）、`--port-range`、
  `--idle-timeout`、`--tcp-socket-buffer`（接收侧）、`--write-mode`
  （接收侧）、checkpoint 参数都在常驻进程启动时固定。`quic`/`both` 且
  指定 `--port-range` 时，启动阶段校验端口数量不少于
  `--quic-connections`。`--start` 会把这些参数完整转发给 detached 子进程。
- `--start` 派生 detached 子进程（`setsid`，stdin/stdout/stderr 重定向到
  `/dev/null`），父进程轮询控制 socket 的 `ping` 就绪后打印
  `qsync server started: pid=... socket=...` 并退出；失败返回非零。日志由
  前台托管方式收集。`--start` 只验证控制 socket 就绪；UDP/TCP 数据端口
  在实际 attach 会话中绑定，绑定失败以会话错误返回。
- `--start` 启动前和前台绑定前都会检查 socket：路径存在但不是 Unix socket
  时拒绝删除；socket 残留但连接被拒时清理重建；已可连接时报告已在运行。
- `--stop` 通过控制 socket 通知 server：停止接收新会话，取消当前活动会话，
  等待 worker 和会话内 QUIC 探测线程退出，关闭监听并删除 socket 后返回
  `stopping`；中断传输保留 `.part`/`.meta`，下次 send 可续传。外部也可以
  直接对前台进程发信号结束，残留 socket 由下次启动清理。
- `send --server-socket PATH` 时远端命令为
  `<remote_bin> server --attach --control-socket PATH`；SSH 目标、控制鉴权、
  数据面 `--data-path` 行为与现有模式一致。
- `--server-socket` 下 `--port-range`、`--quic-connections`、
  `--checkpoint-bytes`、`--checkpoint-interval`、`--idle-timeout`、
  `--write-mode` 等 server 侧参数以常驻进程启动时为准，send 传入非默认值
  会报配置错误（退出码 2）。
  `--parallel`、`--chunk-size`、`--overwrite`、`--blake3`、`--protocol`
  和 `--quic-udp-buffer`（发送端 UDP 缓冲预算）仍按会话生效。
  `--tcp-socket-buffer` 在常驻模式下接收侧以 server 启动参数为准，`send
  --server-socket --tcp-socket-buffer` 配置发送端 socket；需要两端同时生效时
  分别在 server 启动和 send 时指定。

## 2. 控制 socket 与鉴权边界

- 只监听本机 Unix domain socket，不开放额外 TCP 控制端口；socket 权限
  0600，依赖 SSH 与本机用户权限隔离，不新增用户名/密码/token 控制鉴权。
- 控制 socket 上的内部操作使用短行文本：`ping`/`attach`/`stop`，应答
  `pong`/`stopping`；`attach` 成功后直接进入现有 JSON Lines 控制协议
  （协议版本仍为 v3），由常驻 server 发送每会话的 `ready`。
- 数据面仍使用每会话随机 token 的 `AUTH` 帧，与连接令牌隔离；QUIC 数据面
  每会话生成新证书，客户端通过 SSH 控制信道收到的 `ready.quic.cert_hash`
  做指纹 pin。
- 任何人能访问该 SSH 账号或同 UID 下的控制 socket，即可提交传输或覆盖
  目标文件；信任边界与现有 SSH 权限一致。node-agent/SSH 用户应使用同一
  运行用户，不要把 socket 放在其他用户可写的目录。

## 3. 会话与并发模型

- 常驻 server 采用单活动会话（串行）：
  - accept 线程处理控制连接；`attach` 时若已有活动会话，立即返回
    `ControlMessage::Error`（退出码 4，提示 busy），不排队等待。
  - 活动会话由独立 worker 线程执行；会话内控制 EOF/客户端断开触发取消，
    错误只结束当前会话，server 继续服务。
  - 每次会话生成新 token，并按启动配置创建本会话数据面：
    - TCP：按启动参数 `--port-range` 绑定 TCP listener，启用
      `SO_REUSEADDR`，`ready.tcp_port` 返回本会话端口；若启动参数包含
      `--tcp-socket-buffer SIZE`，在发送 `ready` 前对 listener 设置
      `SO_SNDBUF`/`SO_RCVBUF`，accepted TCP socket 继承该设置；
    - QUIC：调用 `QuicServer::bind`，在 `--port-range` 内绑定
      `--quic-connections` 个 UDP socket，创建独立的 Tokio runtime、
      quinn endpoint 和新的自签证书，`ready.quic` 返回
      `{ports, cert_hash, connections}`；
    - `both`：同时创建 TCP listener 和 QUIC server，`ready` 同时携带
      `tcp_port` 与 `quic`。与一次性 server 一致，TCP 绑定失败使本会话失败；
      QUIC 绑定失败记录警告并降级为仅 TCP。
  - 会话结束（成功、错误、取消或 `--stop`）时关闭 listener、QUIC endpoint
    和活动连接，释放 probe channel 中缓存的 shard，join `both` 模式的探测
    accept 线程，并等待所有 `QuicServer`/`QuicShard`/runtime 引用释放后
    worker 才结束。下一次 `attach` 因此可以立即复用同一端口范围。
  - 失败会话返回 error 后 worker 结束，下一次会话重新开始；同一目标的
    `.part`/`.meta` 串行访问不会并发争用。
- 控制连接关闭时：
  - 正常完成：worker 写出 `result` 后 shutdown 控制 socket，attach relay
    收到 EOF 退出，SSH 控制通道按既有 `ControlChannel::finish` 正常结束。
  - 取消/停止：worker 通过既有 cancel 标志终止数据面；接收端取消会通过
    `DataStream` shutdown 关闭 QUIC 连接，已提交 checkpoint 保留；
    `.part`/`.meta` 由既有续传逻辑恢复。
- 每次会话的 QUIC endpoint、证书和 token 都相互独立；前一会话的连接或残留
  UDP 报文不会进入下一会话的 endpoint。

## 4. 传输选择与兼容性

常驻 server 启动时的 `--transport` 是权威能力，客户端按 `ready` 中实际提供
的传输选择：

| 服务端提供 | `--protocol tcp` | `--protocol quic` | `--protocol auto` |
|---|---|---|---|
| 仅 TCP | TCP | 报错 `server did not offer quic transport` | TCP |
| 仅 QUIC | 报错 `server did not offer tcp transport` | QUIC | QUIC |
| TCP + QUIC | TCP | QUIC | 发送端本机可用 BBR：直接选 TCP，不探测；不可用 BBR：沿用 QUIC 握手 RTT/丢包探测，失败回退 TCP |

- `--protocol quic` 可以与 `--server-socket` 一起使用；QUIC 数据面只走直连
  UDP，不能与 `--data-path ssh`/`socks5` 组合（仍为参数错误）。
- `--protocol auto` 配合 `--data-path ssh`/`socks5` 时强制使用 TCP；如果
  服务端只提供 QUIC，会话返回 `server did not offer tcp transport`。
- `--server-socket` 下 QUIC 连接数由常驻进程启动参数决定；`ready.quic.connections`
  是客户端实际使用的连接数，`--parallel` 必须不少于该值，`--quic-udp-buffer`
  按该连接数在发送端均分。send 侧非默认 `--quic-connections` 按配置错误拒绝。
- 一次性 `qsync server --stdio` 路径、SSH 远端命令和 `send` 默认行为保持
  不变；控制协议版本仍为 v3。旧客户端使用 `--server-socket` 时仍按 TCP
  连接；面对仅 QUIC 的常驻 server 会因没有 `tcp_port` 报错。

## 5. QUIC 改造设计决策

- **每次会话新建 QUIC endpoint，不长期持有**：每次 `qsync send` 都是新进程，
  本来就重新做 QUIC 握手，长期 endpoint 不能复用连接，只能省掉证书生成、
  N 个 UDP socket 绑定和 N 个 runtime/endpoint 创建。实测每会话 QUIC
  endpoint 创建开销 N=1 约 0.8 ms、N=16 约 3.5–6.0 ms（见 §7），相对 SSH
  attach 和 10 GiB 级传输可忽略。
- 长期持有 endpoint 需要处理跨会话残留连接、旧连接占用 accept 队列、
  停止活动会话但不关闭共享监听等状态，复杂度和隔离风险不值得。若后续
  在特殊平台发现 endpoint 建立开销偏高，可只把证书和 rustls
  `ServerConfig` 缓存在进程级，仍保持每会话新建 endpoint/runtime。
- **`both` 模式的探测线程属于会话资源**：客户端可能在 `file_info` 前建立
  QUIC 探测连接，因此 `both` 会话需要在发送 `ready` 后启动后台 accept 线程；
  该线程必须共享会话取消标志并在所有退出路径显式 join，防止持有 endpoint
  clone 阻塞下一会话端口绑定。
- **QUIC 改造不改变控制协议和恢复语义**：`ready.quic` 字段、`file_info.transport`
  和 AUTH/checkpoint/续传逻辑沿用现有协议 v3；只调整常驻会话的传输创建、
  客户端选择和资源生命周期。

## 6. 兼容性

- 一次性 `qsync server --stdio` 路径、SSH 远端命令和 `send` 默认行为保持
  不变；控制协议版本仍为 v3。
- 常驻 server 默认仍为 `--transport tcp`；需要 QUIC 时显式使用
  `--transport quic` 或 `--transport both`。
- server 进程退出时删除控制 socket；异常退出残留的 socket 会在下次
  `server --control-socket`/`--start` 时按“存在但不可连接”清理。

## 7. 测试与待验证项

已完成：

- 单元测试：CLI 模式/参数冲突（含常驻 QUIC/both、端口范围校验）、
  `send --server-socket` 允许 QUIC 并拒绝非默认 server 侧参数、attach
  远端命令转义。
- e2e（fake SSH）：
  - TCP 常驻 server 连续两次传输（不同文件+续传）、单端口重复绑定、busy
    拒绝、stop 取消活动会话、`--start` 清理残留 socket 后传输、控制 socket
    缺失错误；
  - QUIC 常驻 server 连续两次传输（含续传）、单 UDP 端口范围立即复用、
    `--stop` 取消等待中的 QUIC 会话；
  - `both` 常驻 server 依次以 TCP、QUIC、`auto` 传输，验证 TCP 会话退出后
    释放 QUIC 端口且不阻塞下一次会话；
  - `--start --transport quic --quic-connections 2` 参数转发及 2 连接 QUIC
    传输；
  - 既有一次性 e2e 回归通过。
- 真实 OpenSSH 跨机验证（2026-12-15，TCP）：`--start`/`--stop`、socket 权限
  0600、重复 `--start` 拒绝、连续两次 10 GiB 传输及并发 busy 拒绝
  （退出码 4）、kill -9 sender 后续传、kill -9 server 后残留 socket 重启
  续传、`--stop` 中断后重启续传；所有目标 SHA-256 一致、无 sidecar 残留、
  一次性 `--stdio` 回归通过。
- 真实 OpenSSH 跨机验证（2026-12-15，QUIC）：r01（kernel 5.4）-> r02
  （kernel 3.10），release 静态 musl 二进制，服务端
  `--transport quic --port-range 41800-41810`，客户端
  `--protocol quic --parallel 8 --chunk-size 8MiB`，10 GiB 源文件：
  - T0 `--start` 启动成功，控制 socket 权限 0600；
  - T1 10 GiB 传输 45.721 s（224.0 MiB/s），1280 chunks，SHA-256 一致；
  - T2 第二次 10 GiB 传输 44.960 s（227.8 MiB/s）；并发 busy attach 返回
    退出码 4 且无目标残留，SHA-256 一致；
  - T3 kill -9 sender 后重跑续传 40.747 s（225.0 MiB/s），134 resumed；
  - T4 传输中 `--stop`（sender rc=4）后 `--start` 重启续传 39.064 s
    （229.8 MiB/s），158 resumed，控制 socket 已清理；
  - T5 kill -9 server 后残留 socket 重启续传 43.218 s（212.3 MiB/s），
    133 resumed；sender 因 QUIC idle timeout 约 60 s 后退出（UDP 无
    CONNECTION_CLOSE，符合预期）；
  - T6 一次性 `--stdio` QUIC 64 MiB 回归通过；
  - 所有目标 SHA-256 一致、无 `.part`/`.meta` 残留、同一 UDP 端口范围连续
    复用成功，测试结束清理 `/dev/shm`。
- 每会话 QUIC endpoint 开销实测（2026-12-15，release 静态 musl；临时插桩
  计时，每配置 25 次、3 次预热，单位 µs，p50/p95）：

  | 配置 | r01 quic 创建 | r01 cleanup | r02 quic 创建 | r02 cleanup |
  |---|---:|---:|---:|---:|
  | quic N=1 | 770 / 1170 | 502 / 515 | 835 / 878 | 380 / 438 |
  | quic N=4 | 1426 / 1854 | 961 / 999 | 1978 / 2163 | 1222 / 1309 |
  | quic N=8 | 2168 / 2480 | 1433 / 1537 | 2915 / 3522 | 2108 / 2266 |
  | quic N=16 | 3459 / 3902 | 2095 / 2817 | 6017 / 6940 | 3955 / 4213 |
  | both N=1（QUIC 部分） | 726 / 1041 | 543 / 628 | 817 / 874 | 500 / 546 |
  | both N=4（QUIC 部分） | 1456 / 1825 | 1012 / 1087 | 1938 / 2008 | 1365 / 1412 |

  TCP listener 绑定基线为 r01 15/38 µs、r02 31/32 µs（p50/p95）；
  `both` 同时包含 TCP listener 和 QUIC endpoint。`cleanup` 为关闭
  endpoint、join 探测线程并释放 runtime 的时间。生产二进制端到端
  `attach`→`Ready` 实测 p50 约 10 ms，主要受控制 socket accept 轮询间隔
  10 ms 影响，无法分辨亚毫秒级差异，因此以插桩计时为准。N=1 创建约
  0.8 ms，N=16 约 3.5–6.0 ms，相对 45 s 的 10 GiB 传输可忽略。
- 常驻模式与一次性 server 的 10GE 端到端对照（2026-12-16）：使用 HEAD
  `9de8845` 静态 musl 二进制，按接收端/固定 transport 分组启动常驻
  server（`--start`/`--stop`，控制 socket 权限 0600），组内通过
  `--server-socket` 串行复用，完成 10GE LAN 双向 + WAN 正向 6 条件
  （24 warm-up + 72 正式测量；最大一组 56 个连续会话）。72/72 正式测量
  `rc=0`、size/SHA-256 通过、UDP 错误 0；与一次性 v0.3.0 结果相比，
  24 组中位数变化的**中位数为 -0.06%**（范围 -5.56% 到 +1.48%），
  未发现系统性吞吐差异；常驻完整队列约 3 小时 01 分 55 秒，与一次性两阶段
  活动耗时几乎相同。注意两臂二进制版本不同（常驻 HEAD vs 一次性 v0.3.0）。
  详见 [10GE 常驻对照报告](../experiments/reports/m9-hb-10ge-persistent.md)。
- 10GE v0.9.0 收尾最小回归（2026-12-26）：v0.9.0 发布二进制、
  `server --start --transport both`，10 GiB tmpfs，LAN 正反向
  `tcp/quic/auto`、WAN 正向 D100/P01 `tcp/quic/auto`、WAN 反向
  `quic/auto` 共 11 warmup + 11 measured 全部通过；相对一次性路径差异
  -2.1%～+1.8%，`auto` 选择一致；详见
  [10GE 报告](../experiments/reports/m9-hb-10ge.md) §11。
- 常驻 server 50GE 阶段验证（2026-12-18）：同一 HEAD `5cd8678` 二进制
  通过 `server --transport both` 串行复用完成 32 GiB LAN 矩阵（5 组
  server：接收端 A/B N=1、接收端 B N=4/8/16；控制 socket 权限 0600）；
  烟测 9/9、probe 12/12、正式 39/39 `rc=0`、size/SHA-256 通过，所有组
  正常 `--start`/`--stop` 且 socket 清理。50GE 正向 TCP/`auto` 中位数
  3678.5/3213.7 MiB/s，反向 TCP 2182.6；QUIC N=1/4/8/16 正向为
  494.1/1695.4/2098.8/1916.1 MiB/s。吞吐仍未用满 50GE，瓶颈在 LACP
  分流和接收端处理，不在常驻控制路径。详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md)。
- 文档同步：用户指南、实现规格、路线图、AGENTS、文档索引和 CHANGELOG。

待执行：

- node-agent 进程托管与并发 server 实例（不同 socket/端口范围）的场景验证。
