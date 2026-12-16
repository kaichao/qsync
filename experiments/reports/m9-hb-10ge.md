# M9 高带宽 10GE 基线测试报告（LAN 与正向 WAN）

日期：2026-12-16（UTC）
状态：10GE 阶段完成；使用 v0.3.0 发布二进制（默认一次性 `server --stdio`
路径），未修改产品代码和默认参数。常驻 server 的 10GE 对照结果见
[m9-hb-10ge-persistent.md](m9-hb-10ge-persistent.md)。WAN 反向/老内核 CUBIC、
10GE 扩展扫描和 50GE/200GE 阶段待执行。

- **Config**：`experiments/configs/m9-hb-10ge.json`（继承 `m9-d3.json` 的
  主机、接口、数据端口和 TCP 默认值；本文件不新增部署细节）
- **Runner**：`experiments/scripts/run_m9_hb.py`（远端全后台队列，支持链路
  基线、协议交错、warm-up、SHA/CPU/RSS/线程/UDP/接口/NIC/IRQ 采集、
  `auto` 实际 transport 记录和 `--status`/`--fetch`）
- **Raw results**：
  - 链路基线：`experiments/results/m9-hb-10ge-link-20261216T052256Z/`
  - 1 GiB 烟测：`experiments/results/m9-hb-10ge-smoke-20261216T052514Z/`
  - LAN 主矩阵：`experiments/results/m9-hb-10ge-lan-20261216T055000Z/`
  - WAN 正向矩阵：`experiments/results/m9-hb-10ge-wan-20261216T102537Z/`
- **二进制**：v0.3.0 静态 musl（两端一致），SHA-256
  `2f5d09fe8a40d5775792daf7abee2a2719fe5b868e3319fbeb8941507d7a6b72`
- **源文件 / 目标**：10 GiB 非周期 `/dev/urandom` 随机数据；源、目标均在
  `tmpfs`（`/dev/shm`）；1 GiB 只用于烟测
- **Host / kernel / CPU / NIC / disk**：两端 24 vCPU、10GE 直连；
  kernel 5.4.17（新内核端，支持 BBR）与 kernel 3.10.0（老内核端，仅
  CUBIC）；MTU 1500；TSO/GSO/GRO 开启；ring/RSS/IRQ、offload 和 qsync
  版本原始快照在各自 `env.json`
- **rustc / cargo**：沿用 v0.3.0 发布产物（rustc 1.100.1）；本轮未重建

## 1. 结论摘要

- **10GE LAN 达到 10GE 线速**：TCP+BBR 和 `auto` 正向中位数
  **1121.1/1121.3 MiB/s**、反向 **1115.1/1114.9 MiB/s**，与 iperf3 的
  **1122–1128 MiB/s** 基线一致；显式 QUIC N=1 正向 **216.5**、反向
  **229.0 MiB/s**，与既有 D3/产品基线同量级。
- **10G WAN 正向 6 条件矩阵符合既有基线**：100 ms/0.1% 下 TCP+BBR
  **188.2** vs W1-0 的 188.4，QUIC N=1 **141.6** vs W1-0 的 141.2；
  200 ms 下 TCP 与 QUIC 接近，200 ms/1% 下 QUIC **62.9** 高于 TCP
  **56.6**（约 +11%）。
- **`auto` 行为符合当前策略**：新内核端（BBR 可用）在 LAN 和全部 6 个
  WAN 条件都选择 TCP+BBR；老内核端 LAN 启用了 `both` 探测，握手 RTT
  2.27–2.94 ms，选择 TCP（CUBIC）。
- **正确性**：LAN 18 次和 WAN 54 次正式测量全部 `rc=0`、目标文件大小和
  SHA-256 精确一致；所有条件的 UDP 错误和 `UdpRcvbufErrors` 均为 0；
  无超时、无残留 netem 或 qsync 进程。
- **未改产品代码/默认值**；本轮测试的是 v0.3.0 的一次性 server 路径，
  不是常驻 server（`--control-socket`/`--server-socket`）路径。

## 2. 方法

- **链路基线**：10GE LAN、无 netem；`iperf3` 正向和反向各测
  `-P 1/8/32`，每次 8 秒并丢弃前 2 秒（`-O 2`）；记录 sent/received
  MiB/s、retransmits 和接口统计。
- **LAN 矩阵**：10 GiB；`tcp`、`quic`、`auto`；正向和反向；产品默认
  参数（TCP `parallel=8`、chunk 16 MiB、inflight 2；QUIC
  `quic_connections=1`、`parallel=8`、chunk 8 MiB、inflight 1；
  `auto` 使用运行期实际 transport 的默认值）；每组方向×协议 1 次丢弃
  warm-up + 3 次正式测量，协议在各轮交错执行。显式 TCP 在新内核端使用
  BBR，在老内核端使用 CUBIC；`auto` 由产品策略选择。
- **WAN 正向矩阵**：发送端为 5.4/BBR 新内核端，接收端为 3.10 老内核端；
  10 GiB；`netem` 只挂在发送端 egress，参数为
  `delay {100,200}ms loss {0.01,0.1,1}% limit 100000 rate 10gbit`，同时
  匹配 TCP 端口和 QUIC UDP 端口；6 条件 × `tcp`/`quic`/`auto`，每组
  1 次丢弃 warm-up + 3 次正式测量，共 18 warm-up + 54 正式测量，协议/
  条件跨轮交错；单次运行上限 1200 秒。每次用例后清理 netem。
- **数据与记录**：每个正式 run 校验目标大小和 SHA-256；源哈希按端点缓存。
  每次 run 采样发送端和接收端进程 CPU、线程数、峰值 RSS、`/proc/net/snmp`
  UDP 计数、`/proc/net/dev` 接口计数、`ethtool -S` 错误计数和接口 IRQ
  计数；环境快照记录内核、MTU、offload、ring、RSS、IRQ 和 qsync SHA。
- **执行方式**：实验脚本在控制端建立远端后台队列，本地只上传配置、查询
  状态和拉取结果；测试前清理两端 `/dev/shm`，结束后再次清理测试目录。
- **烟测说明**：1 GiB 烟测 9/9 通过。烟测时 runner 尚未兼容 v0.3.0 日志
  的 `server_transport=` 字段，烟测 raw CSV 中部分 `auto` 行未记录选择；
  已修正解析器并在正式 LAN/WAN 矩阵中重新记录，正式结果不含该问题。

## 3. 链路基线

10GE 直连，两端 MTU 1500，无 netem：

| 方向 | parallel | sent MiB/s | received MiB/s | retransmits |
|---|---:|---:|---:|---:|
| 正向（新内核端 → 老内核端） | 1 | 1122.30 | 1122.35 | 2 |
| 正向 | 8 | 1122.58 | 1122.65 | 8 |
| 正向 | 32 | 1123.04 | 1122.93 | 2 |
| 反向（老内核端 → 新内核端） | 1 | 1122.30 | 1127.74 | 0 |
| 反向 | 8 | 1122.71 | 1124.91 | 23 |
| 反向 | 32 | 1122.70 | 1123.41 | 4 |

结论：单流、8 流和 32 流均达到约 **1122–1128 MiB/s**，与 10GE 线速一致。

## 4. 1 GiB 烟测

仅验证二进制部署、网络、netem 清理、数据校验和采集链路，不作为性能结论。
9 个 run 全部 `rc=0`、大小和 SHA-256 通过；日志中的 `auto` 选择与实际值：

- LAN 正向：TCP 1114.2、QUIC 212.5、`auto` 1110.6 MiB/s（选择 TCP，BBR）
- LAN 反向：TCP 1051.9、QUIC 226.3、`auto` 1052.3 MiB/s（选择 TCP，探测
  RTT 2.65 ms）
- WAN 正向 100 ms/0.1%：TCP 166.1、QUIC 125.2、`auto` 164.1 MiB/s
  （选择 TCP+BBR）

## 5. 10GE LAN 10 GiB 结果

每组 3 次正式测量，表中为**中位数（最小值–最大值）**；所有 run 均
`rc=0`、size 和 SHA-256 通过。

| 方向 | 协议 | 实际 transport | 吞吐 MiB/s | 说明 |
|---|---|---|---:|---|
| 正向 | tcp | Tcp（BBR） | **1121.1（1120.7–1121.5）** | 显式 TCP，接近线速 |
| 正向 | auto | Tcp（BBR） | **1121.3（1120.8–1121.3）** | `server_transport=Tcp`，`auto_bbr=true` |
| 正向 | quic | Quic（N=1） | **216.5（214.7–221.6）** | 单连接 QUIC |
| 反向 | tcp | Tcp（CUBIC） | **1115.1（1114.7–1115.4）** | 老内核发送端 |
| 反向 | auto | Tcp（探测 RTT 2.27–2.94 ms） | **1114.9（1114.7–1115.0）** | `server_transport=Both`，`auto_bbr=false`，探测选 TCP |
| 反向 | quic | Quic（N=1） | **229.0（219.7–230.1）** | 老内核发送端，新内核接收端 |

资源与错误观测（3 次中位数）：

- LAN 正向 TCP/auto：发送端进程 CPU 约 68%，接收端约 182%；发送端峰值
  RSS 约 10.6 MiB，接收端约 10.3 MiB。
- LAN 正向 QUIC：发送端 CPU 约 85.5%，接收端约 171.8%；峰值 RSS 发送端
  约 60.3 MiB、接收端约 45.4 MiB。
- LAN 反向 QUIC：发送端 CPU 约 138.9%，接收端约 196.1%；峰值 RSS 发送端
  约 52.2 MiB、接收端约 17.0 MiB。
- 全部 LAN run 的发送/接收 UDP 错误和接收 `UdpRcvbufErrors` 均为 0；
  接口 `rx_drop` 绝大多数为 0，LAN 少数 run 为 1，未影响传输和 SHA。

## 6. 10G WAN 正向 6 条件结果

发送端为新内核端（5.4，TCP 使用 BBR），接收端为老内核端（3.10）；每次
warm-up 后做 3 次正式测量。表中为**中位数（最小值–最大值）**。

| 条件 | TCP+BBR | QUIC N=1 | auto（实际 Tcp+BBR） |
|---|---:|---:|---:|
| 100 ms / 0.01% | **203.4（202.9–203.8）** | **169.0（167.4–169.4）** | **203.1（202.9–203.3）** |
| 100 ms / 0.1% | **188.2（187.6–189.6）** | **141.6（140.3–143.1）** | **187.0（186.7–187.2）** |
| 100 ms / 1% | **128.4（128.3–129.8）** | **110.1（110.0–111.6）** | **129.5（129.2–129.9）** |
| 200 ms / 0.01% | **97.4（97.1–97.5）** | **97.7（95.5–99.7）** | **97.4（96.6–97.7）** |
| 200 ms / 0.1% | **86.0（85.8–86.3）** | **80.0（79.1–80.8）** | **86.2（85.0–86.9）** |
| 200 ms / 1% | **56.6（56.3–56.8）** | **62.9（59.2–63.9）** | **56.6（56.6–56.8）** |

资源与错误观测（各 cell 3 次中位数的范围）：

- TCP+BBR：发送端进程 CPU 约 5–18%，接收端约 30–75%；接收端峰值 RSS
  约 10.3 MiB。
- QUIC N=1：发送端 CPU 约 29–60%，接收端约 62–145%；峰值 RSS 发送端
  约 58–60 MiB、接收端约 47–52 MiB。
- 所有 54 个正式 run 的 UDP 错误、接收 `UdpRcvbufErrors` 和接口
  `rx_drop` 均为 0；没有超时或失败 run。

## 7. 观测与解释

1. **10GE LAN 已由 TCP+BBR 达到线速**：TCP 和 `auto` 双向约 1115–1121
   MiB/s，约为 iperf3 基线的 99%–100%；`auto` 在 BBR 可用端直接选
   TCP，在老内核端通过 RTT 探测选 TCP，符合既定策略。
2. **QUIC 单连接仍受用户态包处理限制**：10GE LAN N=1 约 216–229 MiB/s，
   与之前产品基线一致；本轮未做 N=4/8 扩展扫描。
3. **10G WAN 复现既有基线**：100 ms/0.1% 下 TCP 188.2 vs W1-0 188.4，
   QUIC 141.6 vs W1-0 141.2；说明本轮 10 GiB 随机数据和 tmpfs 采集口径
   与 W1-0 一致。
4. **丢包/时延交互**：100 ms 下 QUIC N=1 为 TCP+BBR 的约 75%–86%；
   200 ms/0.01% 两者持平；200 ms/1% 下 QUIC 62.9 对 TCP 56.6（约
   +11%），但本结果为单路径、3 次重复，不据此改变默认协议策略。
5. **`auto` 结果不代表 QUIC**：新内核发送端有 BBR，`auto` 在全部 6 个
   WAN 条件选择 TCP+BBR；老内核发送端/反向 WAN 的 `auto` 行为未在本轮
   覆盖。

## 8. 边界与后续

- 本轮为 **10GE 阶段**，只覆盖 LAN 双向和 WAN 正向 6 条件默认参数；
  未执行 WAN 反向（老内核 CUBIC 发送端）、10GE WAN 扩展扫描
  （QUIC N=4/8、TCP `parallel=8/32`）、50GE 和 200GE 阶段。
- 仅测 `tmpfs` 源/目标，不包含磁盘端到端；WAN 为软件 `netem`，不是真实
  跨城网络或硬件损伤环境。
- 后续完成的常驻 server 对照（HEAD `9de8845`，完整 10GE 矩阵）见
  [m9-hb-10ge-persistent.md](m9-hb-10ge-persistent.md)：24 组中位数变化
  中位数为 -0.06%，未发现系统性吞吐差异；本轮一次性结果仍是该报告的
  历史参照基线。
- 测试运行的是 v0.3.0 发布二进制默认路径：每次 `qsync send` 通过 SSH
  启动一次性 `qsync server --stdio`，传输完成后退出；**没有使用常驻
  server（`--control-socket`/`--start`/`--stop`、`send --server-socket`）
  或新的常驻 QUIC 数据面**。因此本报告结论不能直接替代常驻 server 路径的
  性能证据。
- 未修改产品代码、CLI 默认值或 `auto` 策略；后续按测试计划推进 WAN
  反向/老内核慢速点、扩展扫描和 50GE/200GE 的硬件/netem 可行性检查。
- 相关入口：`experiments/configs/m9-hb-10ge.json`、
  `experiments/scripts/run_m9_hb.py`、计划文档
  `experiments/reports/m9-high-bandwidth-plan.md`。

## 9. Raw-data integrity

- 链路基线：`link-baseline.csv`、`link-baseline.json`、原始 iperf3 JSON、
  `env.json` 存在；6/6 `rc=0`。
- 烟测：`results.csv`、`results.jsonl`、`env.json`、逐 run 日志存在；
  9/9 `rc=0`、size/SHA 通过。
- LAN 主矩阵：`results.csv`、`results.jsonl`、逐 run 日志和 metrics、
  `env.json` 存在；18/18 正式 run `rc=0`、`size_ok=true`、`sha_ok=true`。
- WAN 正向矩阵：`results.csv`、`results.jsonl`、逐 run 日志和 metrics、
  `env.json` 存在；54/54 正式 run `rc=0`、`size_ok=true`、
  `sha_ok=true`。
- 测试结束后清理了两端 `/dev/shm/m9-hb`，确认 netem 已清空且无残留
  qsync 进程；原始结果已拉取到本地 `experiments/results/`（不入库）。
