# qsync 文档索引

qsync 是单文件、高吞吐、可断点续传的点对点传输工具。当前功能总览、安装和快速
开始见根目录 [README](../README.md)，用户操作和参数见
[用户指南](user-guide.md)，协议、CLI 和恢复语义见
[v0.1 实现规格](v0.1-implementation-spec.md)。

## 当前状态

- **最新发布**：v0.9.0（2026-12-25，[发布说明](release-notes-v0.9.0.md)），
  包含常驻 server（TCP/QUIC）、SSH/SOCKS5 数据通道、显式高 BDP 调优、
  `--write-mode direct`、接收端提交流水线和 bond 自适应流均衡；控制协议
  为 v3。
- **`main` 分支在 v0.9.0 之后已完成、尚未进入发布包**：checkpoint/meta v2
  增量持久化（2027-01-02）、发送端 `--bw-limit`（2027-01-01）、
  `qsync receive` SSH 拉取与直连/QUIC/多承载阶段 1/2（2027-01-02）、
  `qsync send` 多 SSH 隧道（2027-01-02）。控制协议仍为 v3，帧格式不变；
  meta v2 会把 `.meta` 升级为 v2，旧版本 qsync 以退出码 9 拒绝。
- **验证**：当前全量 `cargo test --workspace` 296 项（其中 `qsync` e2e 76
  项），`cargo fmt --all -- --check` 和 `cargo clippy --workspace
  --all-targets -- -D warnings` 通过；各特性的真实验证与待验证项见对应设计
  文档和 [路线图](roadmap.md)。历史实验、决策和阶段验收摘要见路线图
  §7/§10 及实验报告。

## 建议阅读顺序

1. [README](../README.md)：最短入口、安装、容器发送示例和退出码。
2. [v0.9.0 发布说明](release-notes-v0.9.0.md)：产物、安装、升级兼容性、
   常驻 server、数据通道、显式调优和边界。
3. [用户指南](user-guide.md)：容器部署、传输、续传、防火墙/NAT、故障排查。
4. [路线图与决策记录](roadmap.md)：当前缺口、M6 计划、功能取舍。
5. [v0.1 实现规格](v0.1-implementation-spec.md)：协议、CLI、meta/checkpoint。
6. [项目目录规划](project-layout.md)：目录边界和多阶段原型规则。
7. [CHANGELOG](../CHANGELOG.md)：版本变更记录。
8. [AGENTS.md](../AGENTS.md)：编码代理的构建、测试、协议和 Git 规则。
9. [M4 报告](../experiments/reports/m4-ssh-integration.md)：SSH 控制协议和
   loopback 验证。
10. [M5 容器报告](../experiments/reports/m5-baseline.md)：真实 sshd 容器、
    kill -9 续传、ACK-loss/rename 故障测试。
11. [M5 物理 10GE 报告](../experiments/reports/m5-physical.md)：磁盘/tmpfs
    对比和静态 musl。
12. [M5 NAT/防火墙报告](../experiments/reports/m5-nat.md)：三容器 DNAT/
    MASQUERADE 和端口白名单验证。
13. [M7 WAN 报告](../experiments/reports/m7-wan.md)：高延时/丢包下 CUBIC 与
    BBR 对比，以及 QUIC 评估。
14. [M9 Q0 报告](../experiments/reports/m9-q0.md)：quinn 静态 musl、
    老内核/新内核 WAN 筛选和 10 GiB 决定性单元。
15. [M9 Q4 报告](../experiments/reports/m9-q4.md)：产品路径 WAN 矩阵、
    容器 NAT/UDP、loopback 续传和 v0.2.0 发布验证。
16. [M9 Q5 报告](../experiments/reports/m9-q5.md)：checkpoint 默认值优化、
    Q4 矩阵复测、P1 QUIC 默认值和剩余优化方向。
17. [M9 D1 多连接原型报告](../experiments/reports/m9-multi.md)：N 条 QUIC
    连接的 10GE LAN、1/10 Gbps WAN 扩展性和 D1 门槛判定。
18. [M9 D2 多连接产品报告](../experiments/reports/m9-d2.md)：协议 v3、
    `--quic-connections`、10GE LAN/老内核 1 Gbps 产品路径和 D2 门槛。
19. [M9 D3 多连接发布验证报告](../experiments/reports/m9-d3.md)：完整
    N 矩阵、10 GiB 持续性、auto、kill -9/交叉续传和 D3 门槛。
20. [M9 W1-0 10G WAN 基线 profiling 报告](../experiments/reports/m9-w1.md)：
    v0.3.0 产品基线、TCP+BBR 对照、GSO/GRO 能力检查和 perf 分解。
21. [M9 W1-1 10G WAN 接收端缓冲、锁归因与分配器实验报告](../experiments/reports/m9-w1-1.md)：
    UDP 缓冲扫描、锁/Futex 归因、分配观测和 mimalloc/jemalloc 通用回归。
22. [M9 W2/P6 QUIC 拥塞控制与库选型 A/B 报告](../experiments/reports/m9-w2-p6.md)：
    统一受控原型 harness 下 quinn/noq/s2n-quic 10G WAN 主 A/B 和负结果。
23. [M9 高带宽 10GE 报告](../experiments/reports/m9-hb-10ge.md)：
    10GE LAN 双向、WAN 正向 6 条件、1 GiB 烟测和链路基线；§10 为
    v0.9.0 混合内核补全矩阵（LAN 扩展扫描、WAN 反向/老内核 CUBIC）；
    §11 为 v0.9.0 收尾验证（常驻 server、SSH/SOCKS5、iptables 端口段）。
24. [M9 高带宽 10GE 常驻 server 对照报告](../experiments/reports/m9-hb-10ge-persistent.md)：
    常驻 server 完整 10GE 矩阵、与一次性 server 的逐项吞吐对照和连续会话验证。
25. [M9 高带宽 50GE 基线报告](../experiments/reports/m9-hb-50ge.md)：
    常驻单 server 多连接 32 GiB LAN 矩阵、链路/NUMA/netem 可行性、
    TX 发送侧突发丢包定位及 2026-12-22 LAN 性能优化与 bond 流均衡。

## 设计与计划

- [QUIC 数据面设计与实施计划](quic-data-plane.md)：M9 的 CLI、控制协议
  v2/v3、传输映射、TLS、多连接阶段和验收标准。
- [SSH 数据通道保底设计](ssh-data-channel.md)：SSH TCP 端口转发回退、
  `--data-path` 行为、隧道生命周期和验收条件；§9 为接收端发起 SSH 的
  pull 型 `qsync receive` 设计与实现（2026-12-30）；§10 为 `qsync send`
  多 SSH 隧道支持设计与实现（2027-01-02，`--ssh-carriers auto|1|2|3`，
  默认最多 3 条独立 `ssh -N -L`，按 `i % N` 轮询数据流）。
- [SOCKS5 TCP 数据通道设计与边界](socks5-data-path.md)：`--data-path socks5`
  行为、SOCKS5 握手、性能/安全边界和待验证项。
- [常驻 server 设计与边界（TCP / QUIC）](persistent-server.md)：
  `--control-socket`/`--start`/`--stop`、`send --server-socket`、串行会话、
  QUIC 会话生命周期、安全边界和待验证项。
- [接收端写路径优化方案](write-path-optimization.md)：
  同 inode `pwrite` 争用的候选方案、分片暂存/合并设计、Phase 0 微基准
  结果、C1 负结果与移除、C2 原型及 `--write-mode` 产品化、NVMe A/B
  与回退验证和默认化门槛。
- [带宽限制设计（`--bw-limit`）](bandwidth-limit.md)：发送端共享节拍器
  限速、CLI 单位、TCP/QUIC/SSH/SOCKS5/receive 覆盖范围、帧粒度与
  idle timeout 边界、测试验收。
- [checkpoint/meta 持久化优化设计](checkpoint-meta-optimization.md)：
  meta v2 快照 + append-only 增量日志、周期压缩、v1 兼容迁移、提交触发
  宽限期与通用/50GE 验收；实现完成（2027-01-02），fmt/clippy/workspace
  测试通过，50GE/LAN 性能回归与 NFS 实机烟测待执行。
- [receive 数据通路自适应优化设计](receive-data-path-optimization.md)：
  接收端直连/QUIC 与 50GE 能力复用、固定最多 3 条独立反向 SSH 数据承载
  （`--ssh-carriers auto|1|2|3`，按 `min(3, parallel)` 选择，不做运行时
  增益扩容）、安全/协议边界及分阶段验收；阶段 1（共享连接栈、
  direct/auto/QUIC/50GE 参数、直连监听与 socket buffer）和阶段 2
  （固定最多 3 条独立反向 SSH 承载、重复 `--connect` 轮询流分配）均已
  实现（2027-01-02），阶段 3 全量回归待执行。

## 背景

- [设计启示](qsync-design-insights.md)：原始设计讨论和取舍；当前实施口径以
  [v0.1 实现规格](v0.1-implementation-spec.md) 和 [路线图](roadmap.md) 为准。

## 文档分工

- **README**：最短入口，不展开内部细节。
- **用户指南**：用户操作和运维路径；容器优先。
- **路线图**：计划、缺口、架构决策和功能取舍。
- **实现规格**：协议、CLI、meta、checkpoint 和验收标准。
- **项目目录规划**：仓库结构、依赖方向和多阶段规则。
- **实验报告**：可复现实验的证据和结论，不是用户指南。
- **AGENTS.md**：代理规则；不重复用户文档。

## 阶段状态

> 下表的测试数量是各特性完成时的验证记录；当前分支全量测试结果见上方“当前状态”。

| 阶段 | 内容 | 状态 |
|---|---|---|
| M1 | 多 TCP 连接吞吐基线 | 完成 |
| M2 | 56 B 帧、BLAKE3、chunk 哈希、ACK | 完成 |
| M3 | `.part`/`.meta`、checkpoint、kill -9 恢复 | 完成 |
| M4 | SSH 控制协议、真实 `qsync` 二进制接入 | 完成 |
| M5 | 真实 sshd 容器、物理 10GE、NAT、故障注入 | 完成 |
| M6 | 发布与可复现交付 | 完成（v0.1.0 已发布） |
| v0.1.1 | 最小进度行、IPv4/IPv6 双栈监听 | 完成（已发布） |
| M8 | QUIC 数据面评估（老内核 WAN 动机） | 完成 |
| M9 | QUIC 数据面集成（老内核 WAN 条件化） | Q0-Q5 完成（T2 后 Q-G2 93.9%）；P4 多连接 D1/D2/D3 完成（D3 2026-12-14，默认 1 连接）；v0.2.0 已发布；v0.3.0 已发布（2026-12-14）；W1-0 完成（2026-12-14）；W1-1 完成（2026-12-15，W1-2 未达标，分配器替换方向停止）；P6（W2）完成并停止（2026-12-15，主门槛未通过，继续 quinn） |
| v0.9.0 | 常驻 server、SSH/SOCKS5 数据通道、高 BDP TCP 调优、direct 写路径、提交流水线、bond 流均衡 | 发布（2026-12-25） |
| SSH 数据通道 | `--data-path auto\|direct\|ssh`，独立 `ssh -N -L` TCP 转发回退；2027-01-02 新增 send 固定最多 3 条独立 `ssh -N -L` 多隧道（`--ssh-carriers auto\|1\|2\|3`，默认 `auto = min(3, parallel)`，数据流按 `i % N` 轮询，额外隧道失败降级，主/额外隧道启动失败最多重试 3 次） | 实现完成（2026-12-15）；方案评审确定独立隧道（2026-12-22，不复用控制 SSH stdio，不新增 SSH 服务端端口，禁用隧道压缩，Linux `PR_SET_PDEATHSIG` 防遗留）；fake SSH e2e、真实 OpenSSH 容器和跨机 10GE 验证通过（2026-12-22：显式隧道、auto 回退、SSH config 别名、ProxyJump、AllowTcpForwarding 禁用错误路径、1 GiB kill -9 续传、10 GiB 传输）；2026-12-26 在 10GE 双机用接收端 iptables 完成端口段阻断/`auto` 回退/放行验证（物理硬件防火墙/云安全组未验证）；2027-01-02 完成 send 多隧道与公共 `ssh_carriers` 抽取，fake SSH e2e 新增 8 项，当时 fmt/clippy/workspace 295 项测试（e2e 76 项）通过，真实 OpenSSH 多隧道实机验证待执行；见 [ssh-data-channel.md](ssh-data-channel.md) §10 |
| SOCKS5 数据通道 | `--data-path socks5` + `--socks5`，外部 SOCKS5 TCP `CONNECT`（可选认证） | 实现完成（2026-12-15）；fake SOCKS5 e2e 通过；2026-12-26 用本机 OpenSSH `ssh -N -D` 真实 SOCKS5 代理完成 1 GiB 传输（162.7 MiB/s）和 kill -9 续传验证；认证/远端代理/异常/独立性能基准待执行 |
| qsync receive（SSH pull） | 接收端发起 SSH，隐藏 `qsync sender --stdio`；默认 `ssh` 反向转发，新增 `direct`/`auto` 直连 TCP/QUIC、send 能力复用及固定最多 3 条反向 SSH 多承载 | 最小实现（2026-12-30）与真实 OpenSSH 容器验证通过；阶段 1（2027-01-02）新增 `--data-path`、`--protocol`、`--quic-*`、`--tcp-socket-buffer`、`--port-range`、`--data-bind`、`--data-host`；阶段 2（2027-01-02）新增 `--ssh-carriers auto\|1\|2\|3`（默认 `min(3, parallel)`）、独立 `ssh -N -R` 额外承载、失败降级/端口重试和重复 `--connect` 轮询流分配；公共 `ssh_carriers` 抽取并接入 send；当时 fake SSH e2e 76 项、workspace 295 项测试通过，fmt/clippy 通过；50GE 与 1 Gbps/多千兆实机性能回归待执行；见 [ssh-data-channel.md](ssh-data-channel.md) §9 与 [receive-data-path-optimization.md](receive-data-path-optimization.md) |
| 带宽限制（`--bw-limit`） | 发送端共享节拍器聚合限速，覆盖 TCP/QUIC/SSH/SOCKS5/`auto`/常驻 send/receive | 实现完成（2027-01-01）并复查通过；实现时 fmt/clippy/workspace 245 项测试通过（覆盖 TCP/QUIC/SSH 隧道/SOCKS5/`receive` 转发/常驻 send/续传和 idle timeout）；见 [bandwidth-limit.md](bandwidth-limit.md) |
| checkpoint/meta 持久化优化 | meta v2 快照 + 增量日志、周期压缩、v1 兼容迁移、提交触发宽限期 | 实现完成（2027-01-02）；实现时 fmt/clippy/workspace 260 项测试通过；50GE/LAN 性能回归与 NFS 实机烟测待执行；见 [checkpoint-meta-optimization.md](checkpoint-meta-optimization.md) |
| 常驻 server（TCP/QUIC） | `server --control-socket/--start/--stop` + `send --server-socket`，Unix socket 串行会话，每会话独立数据面 endpoint | TCP：fake SSH e2e 与真实 OpenSSH 跨机 10 GiB 验证通过；QUIC/`both`：fake SSH e2e 与真实 OpenSSH 跨机 10 GiB 连续传输/busy/kill -9/stop 续传验证通过（2026-12-15），endpoint 开销已实测 |
| 高带宽测试 | 高带宽 LAN 与仿真 WAN 测试计划（10GE/50GE/200GE） | 10GE LAN 双向、WAN 正向 6 条件和常驻 server 对照完成（2026-12-16）；10GE v0.9.0 混合内核补全矩阵完成（2026-12-25/26，158+50 全部通过，覆盖 LAN 扩展扫描、WAN 反向和老内核 CUBIC）；10GE v0.9.0 收尾验证完成（2026-12-26：常驻 server 最小回归 11+11、SSH/SOCKS5 实路径与 kill -9 续传、iptables 端口段阻断/`auto` 回退/放行）；50GE LAN 32 GiB 与 50GE WAN 6 条件默认/调优正式矩阵完成（2026-12-24 16 小时矩阵，183+61 全部通过；调优 TCP 884.7–2643.9 MiB/s、QUIC 578.4–1358.7 MiB/s）；2026-12-25 完成 P1/P1B 回归 A/B、P2 QUIC 窗口原型、C2 产品化（`--write-mode buffered\|direct`）、50GE 最小回归（5/5）和 commit 流水线 NVMe A/B（buffered XFS +35.3%、ext4 +12.6%，保留）；待补全：50GE WAN 反向/老内核 CUBIC、50GE NVMe 存储到存储和 200GE（受环境限制） |

## 实验报告

- [M1 TCP baseline](../experiments/reports/m1-tcp-baseline.md)
- [M2 frame/checksum baseline and tuning](../experiments/reports/m2-chunk-baseline.md)
- [M3 kill -9 resume](../experiments/reports/m3-resume.md)
- [M4 SSH control plane and real binary](../experiments/reports/m4-ssh-integration.md)
- [M5 real-SSH container baseline](../experiments/reports/m5-baseline.md)
- [M5 physical 10GE baseline](../experiments/reports/m5-physical.md)
- [M5 NAT and firewall validation](../experiments/reports/m5-nat.md)
- [M7 WAN baseline (CUBIC vs BBR)](../experiments/reports/m7-wan.md)
- [M8 QUIC vs TCP data plane](../experiments/reports/m8-quic.md)
- [M9 Q0 quinn stack validation](../experiments/reports/m9-q0.md)
- [M9 Q4 product-path WAN matrix](../experiments/reports/m9-q4.md)
- [M9 Q5 checkpoint optimization](../experiments/reports/m9-q5.md)
- [M9 D1 multi-connection prototype](../experiments/reports/m9-multi.md)
- [M9 D2 multi-connection product integration](../experiments/reports/m9-d2.md)
- [M9 D3 multi-connection release validation](../experiments/reports/m9-d3.md)
- [M9 W1-0 10G WAN baseline profiling](../experiments/reports/m9-w1.md)
- [M9 W1-1 10G WAN receiver buffer, lock attribution and allocator experiments](../experiments/reports/m9-w1-1.md)
- [M9 W2/P6 QUIC congestion control and library selection A/B](../experiments/reports/m9-w2-p6.md)
- [M9 high-bandwidth 10GE baseline](../experiments/reports/m9-hb-10ge.md)
- [M9 high-bandwidth 10GE persistent-server comparison](../experiments/reports/m9-hb-10ge-persistent.md)
- [M9 high-bandwidth 50GE baseline](../experiments/reports/m9-hb-50ge.md)

实验配置和运行脚本在 [`experiments/`](../experiments/README.md)；原始结果在
`experiments/results/`，不入库；测试数据在 `testdata/`，不入库。
