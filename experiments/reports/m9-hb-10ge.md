# M9 高带宽 10GE 测试报告（基线、常驻对照、补全矩阵与收尾验证）

日期：2026-12-16（UTC，v0.3.0 基线）；2026-12-25/26（UTC，v0.9.0
混合内核补全矩阵，见 §10）；2026-12-26（UTC，v0.9.0 收尾验证，见 §11）
状态：10GE 阶段完成；v0.3.0 基线使用 v0.3.0 发布二进制（默认一次性
`server --stdio` 路径），未修改产品代码和默认参数。常驻 server 的 10GE
对照结果见 [m9-hb-10ge-persistent.md](m9-hb-10ge-persistent.md)。WAN
反向/老内核 CUBIC、LAN 扩展扫描已由 §10 的 v0.9.0 混合内核补全矩阵覆盖；
10GE 环境下线前的 v0.9.0 常驻 server、SSH/SOCKS5 数据通道和 iptables
端口段收尾验证见 §11；50GE WAN 反向/老内核 CUBIC、50GE NVMe 存储到存储
和 200GE 阶段待执行或受环境限制。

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

- 本节（§1–§9）为 **10GE 基线阶段**，使用 v0.3.0 只覆盖 LAN 双向和
  WAN 正向 6 条件默认参数；WAN 反向（老内核 CUBIC 发送端）、LAN 扩展扫描
  （QUIC N=4/8、TCP `parallel=1/32`）已由 §10 的 v0.9.0 混合内核补全矩阵
  覆盖；50GE NVMe 存储到存储和 200GE 阶段仍未执行或受环境限制。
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
- 未修改产品代码、CLI 默认值或 `auto` 策略；WAN 反向/老内核慢速点和
  LAN 扩展扫描随后在 §10 完成，剩余 50GE/200GE 阶段按测试计划推进。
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

## 10. 10GE v0.9.0 混合内核补全矩阵（2026-12-25/26）

本节补齐 10GE 的 WAN 反向、老内核 CUBIC 慢速点和 LAN 扩展扫描，使用
v0.9.0 发布二进制，不修改产品代码和默认参数。

- **Config**：`experiments/configs/m9-hb-10ge-v090.json`（继承
  `m9-d3.json` 的主机、接口、数据端口和 TCP 默认值）
- **Runner**：`experiments/scripts/run_m9_hb.py`（`--remote-exec` 全后台
  队列；远端编排脚本 `run_stages.sh` 逐阶段执行、独立输出和 status/log）
- **Raw results**：`experiments/results/m9-hb-10ge-v090-20261225/`
  （`out/<stage>/`、`config.json`、`run_m9_hb.py`、`run_stages.sh`、
  `queue-status.log`、`orchestrator-logs/`、`raw_notes.md`、
  `SHA256SUMS`，不入库）
- **二进制**：v0.9.0 静态 musl（两端一致），SHA-256
  `ef2dd8e95ceb782d8721af4f9792b963bfb68d093595f8d719272d5fb3cfc43b`
- **路径与参数**：一次性 `server --stdio`，默认参数（TCP `parallel=8`、
  chunk 16 MiB、inflight 2；QUIC `quic_connections=1`、`parallel=8`、
  chunk 8 MiB、inflight 1、UDP buffer 64 MiB）；`--write-mode buffered`；
  未设置 `--tcp-socket-buffer`。runner 自动将两端
  `rmem_max/wmem_max` 设为 256 MiB 并在结束后恢复拥塞控制设置。
- **数据与网络**：10 GiB 非周期 `/dev/urandom` 随机数据，源/目标均为
  `tmpfs`（`/dev/shm`）；烟测 1 GiB。两端 24 vCPU、MTU 1500、10GE 直连；
  新内核端 5.4.17 UEK（BBR），老内核端 3.10.0（仅 CUBIC）。WAN 仅在发送端
  egress 挂 netem：`delay {100,200}ms loss {0.01,0.1,1}% limit 100000
  rate 10gbit`，同时匹配 TCP dport 和 QUIC UDP 端口，每个 case 后清理。
- **执行方式**：远端连续后台队列 2026-12-25T10:46:46Z 启动，
  2026-12-26T02:44:18Z 完成（约 15 小时 58 分），共 10 个阶段、
  **158 measured + 50 warmup**：158 measured 全部 `rc=0`、
  `size_ok=true`、`sha_ok=true`，50 warmup 全部 `rc=0`、
  `size_ok=true`（runner 仅对 measured 做 SHA-256 校验）；结束后两端
  `/dev/shm` 和临时文件已清理。

### 10.1 结论摘要

- **全部通过**：158 次正式测量和 50 次 warmup 均 `rc=0`、目标大小通过；
  158 次正式测量 SHA-256 全部通过（warmup 不做 SHA 校验）；无残留
  netem、qsync 进程或测试数据。
- **LAN 默认回归与 v0.3.0 基线一致**：TCP/`auto` 正向
  **1121.0/1121.2**、反向 **1115.1/1114.6 MiB/s**，接近 10GE 线速；
  QUIC N=1 正向 **222.7**、反向 **226.5 MiB/s**，相对 §5 基线变化
  -1.1% 到 +2.9%。
- **LAN 扩展扫描**：TCP P32 正向/反向 **1121.1/1119.0**，P1 为
  **891.5/1086.7**；QUIC N4/N8 正向 **500.0/609.5**、反向
  **701.1/1080.4 MiB/s**。正向（老内核接收端）多连接接收端
  `UdpRcvbufErrors` 为 2.58–3.52M，反向（新内核接收端）基本为 0。
- **WAN 正向 6 条件复现 v0.3.0 基线**：TCP+BBR 56.2–202.9、QUIC N=1
  58.8–169.9、`auto` 57.0–203.0 MiB/s；除 D200/P1 QUIC（58.8 vs
  62.9，-6.5%）外，其余与 §6 差异在 ±4% 内。
- **WAN 反向 `auto` 全部选择 QUIC**：老内核发送端在 6 个 WAN 条件均探测到
  102/202 ms 握手 RTT 并选 QUIC；`quic`/`auto` 中位数
  65.6–147.8/65.6–144.8 MiB/s，`auto` 与显式 QUIC 基本一致。
- **老内核 TCP+CUBIC 反向**：0.01% 丢包快速点为 D100 135.5、D200
  64.6 MiB/s；0.1%/1% 慢速点为 D100/P01 **8.4**、D100/P1 **1.8**、
  D200/P01 **5.6**、D200/P1 **1.0 MiB/s**。1% 丢包下 CUBIC 仅为
  QUIC 的约 1/65–1/69，0.1% 下约 1/15–1/17，支持老内核 WAN 由 `auto`
  选择 QUIC 的产品策略。
- **`auto` 行为符合策略**：新内核发送端（LAN 和 WAN 正向）全部选
  TCP+BBR；老内核发送端 LAN 由 RTT 探测（2.31–2.82 ms）选 TCP，WAN
  反向全部选 QUIC（RTT 102.2–102.7/202.3–202.9 ms，握手丢包 0）。
- **未改产品代码/默认值**；本轮使用一次性 `server --stdio` 路径。

### 10.2 阶段、规模与耗时

| 阶段 | 内容 | measured + warmup | 单次超时(s) | 阶段耗时 |
|---|---|---:|---:|---:|
| `00-smoke` | 1 GiB 烟测（LAN/WAN 正反向、N8、TCP P32） | 16 + 0 | 2400（WAN 反向 1800） | 5m51s |
| `01-lan-default` | LAN 正反向 × tcp/quic/auto | 18 + 6 | 2400 | 23m09s |
| `02-lan-scan` | TCP P1/P32、QUIC N4/N8（parallel=32）正反向 | 24 + 8 | 2400 | 24m05s |
| `03-wan-forward` | 6 条件 × tcp/quic/auto，新内核发送端 | 54 + 18 | 2400 | 2h40m25s |
| `04-wan-reverse-qa` | 6 条件 × quic/auto，老内核发送端 | 36 + 12 | 3600 | 1h46m04s |
| `05-wan-reverse-tcpfast` | CUBIC D100/P001、D200/P001 | 6 + 2 | 7200 | 19m43s |
| `06a-wan-reverse-tcp-D100-P01` | CUBIC D100/P01 | 1 + 1 | 7200 | 42m42s |
| `06b-wan-reverse-tcp-D100-P1` | CUBIC D100/P1 | 1 + 1 | 14400 | 3h05m22s |
| `06c-wan-reverse-tcp-D200-P01` | CUBIC D200/P01 | 1 + 1 | 10800 | 1h01m36s |
| `06d-wan-reverse-tcp-D200-P1` | CUBIC D200/P1 | 1 + 1 | 21600 | 5h28m35s |

说明：正式矩阵每条件 1 次丢弃 warmup + 3 次 measured，协议/条件跨轮交错；
老内核 CUBIC 慢速点降为 1 次 warmup + 1 次 measured，且每个慢速条件独立
stage，避免 warmup 失败或超时中断后续条件。烟测不计入性能结论。

### 10.3 1 GiB 烟测

16 个 run 全部 `rc=0`、大小和 SHA-256 通过：

- LAN 正向：TCP 1114.1、QUIC 213.5、`auto` 1115.0（`Tcp`，BBR）；
  反向：TCP 1051.0、QUIC 226.1、`auto` 1051.4（`Tcp`，探测 RTT
  2.831 ms）。
- LAN N8 QUIC：正向 475.1、反向 915.6；TCP P32：正向 1109.6、反向
  1084.4 MiB/s。
- WAN 正向 100 ms/0.1%：TCP 162.6、QUIC 115.8、`auto` 166.3
  （`Tcp`，BBR）；WAN 反向：TCP 6.9、QUIC 123.0、`auto` 124.2
  （`Quic`，探测 RTT 102.479 ms）。

### 10.4 LAN 默认与扩展扫描（10 GiB）

每组 3 次正式测量，表中为**中位数（最小值–最大值）**；所有 measured
run 均 `rc=0`、size 和 SHA-256 通过。

| 方向 | 协议 | 实际 transport | 吞吐 MiB/s | 说明 |
|---|---|---|---:|---|
| 正向 | tcp | Tcp（BBR） | **1121.0（1120.7–1121.7）** | 接近线速 |
| 正向 | auto | Tcp（BBR） | **1121.2（1120.8–1121.6）** | `server_transport=Tcp`，`auto_bbr=true` |
| 正向 | quic | Quic（N=1） | **222.7（219.4–226.7）** | 默认单连接 |
| 反向 | tcp | Tcp（CUBIC） | **1115.1（1114.6–1115.1）** | 老内核发送端 |
| 反向 | auto | Tcp（探测 RTT 2.31–2.82 ms） | **1114.6（1114.1–1114.7）** | `Both`，探测选 TCP |
| 反向 | quic | Quic（N=1） | **226.5（208.4–228.5）** | 老内核发送端 |

LAN 扩展扫描（默认参数之外的显式 CLI 参数，1 warmup + 3 measured）：

| 方向 | 配置 | 吞吐中位数（最小–最大）MiB/s | 说明 |
|---|---|---:|---|
| 正向 | TCP P1 | 891.5（851.5–915.8） | 单连接低于线速 |
| 正向 | TCP P32 | 1121.1（1121.0–1121.5） | 达到线速 |
| 反向 | TCP P1 | 1086.7（1042.8–1103.2） | 老内核发送端 |
| 反向 | TCP P32 | 1119.0（1119.0–1119.3） | 达到线速 |
| 正向 | QUIC N4 P32 | 500.0（476.8–522.8） | 接收端 `UdpRcvbufErrors` 2.59–2.96M |
| 正向 | QUIC N8 P32 | 609.5（596.2–611.1） | 接收端 `UdpRcvbufErrors` 1.70–3.52M |
| 反向 | QUIC N4 P32 | 701.1（669.1–726.7） | 接收端 `UdpRcvbufErrors` 0 |
| 反向 | QUIC N8 P32 | 1080.4（1074.3–1081.9） | 接收端 `UdpRcvbufErrors` 0（1 次为 2184） |

资源观测（3 次中位数）：

- LAN 默认 TCP/auto：发送端 CPU 约 65–106%，接收端约 145–192%；QUIC N1
  发送端约 85–139%，接收端约 169–196%。峰值 RSS 除 QUIC 约 52–60 MiB /
  17–57 MiB 外均约 10–14 MiB。
- LAN 扫描 QUIC 多连接接收端 CPU 较高：正向 N8 约 801%（发送端 341%），
  反向 N8 约 859%（发送端 796%）；峰值 RSS 约 245–305 MiB（发送端）/
  149–239 MiB（接收端）。TCP P1/P32 发送端 CPU 约 44–143%、接收端约
  98–259%。

### 10.5 WAN 正向 6 条件（新内核发送端）

发送端为 5.4/BBR 新内核端，接收端为 3.10 老内核端；每组 1 warmup +
3 measured，表中为**中位数（最小值–最大值）**，单位 MiB/s：

| 条件 | TCP+BBR | QUIC N=1 | auto（实际 Tcp+BBR） |
|---|---:|---:|---:|
| 100 ms / 0.01% | 202.9（202.8–204.2） | 169.9（164.9–170.8） | 203.0（202.5–203.9） |
| 100 ms / 0.1% | 188.4（187.7–189.4） | 142.6（130.1–143.0） | 188.1（187.1–188.7） |
| 100 ms / 1% | 128.8（127.8–130.2） | 108.4（104.1–108.5） | 129.2（128.9–129.7） |
| 200 ms / 0.01% | 97.2（96.9–97.5） | 97.3（95.6–97.9） | 97.4（97.2–97.7） |
| 200 ms / 0.1% | 85.7（85.6–86.3） | 83.1（80.1–84.8） | 86.1（86.0–86.5） |
| 200 ms / 1% | 56.2（56.1–56.5） | 58.8（57.3–59.4） | 57.0（57.0–57.4） |

- 与 §6 v0.3.0 基线一致：除 D200/P1 QUIC 58.8 vs 62.9（-6.5%）外，其余
  差异在 ±4% 内。
- 资源与错误：TCP+BBR 发送端 CPU 约 5–18%、接收端约 28–77%；QUIC N=1
  发送端约 28–59%、接收端约 60–146%；峰值 RSS QUIC 约 57–60 MiB（发送
  端）/45–53 MiB（接收端）。全部 54 个正式 run 的 UDP 错误和接口
  `rx_drop` 为 0。

### 10.6 WAN 反向 quic/auto 6 条件（老内核发送端）

发送端为 3.10 老内核端（无 BBR），接收端为 5.4 新内核端；`auto` 使用
`Both` 探测。每组 1 warmup + 3 measured，表中为**中位数（最小值–最大值）**，
单位 MiB/s：

| 条件 | QUIC N=1 | auto（实际 Quic） | auto 握手 RTT (ms) |
|---|---:|---:|---:|
| 100 ms / 0.01% | 147.8（143.7–147.8） | 144.6（144.4–148.8） | 102.2–102.7 |
| 100 ms / 0.1% | 146.4（142.8–147.9） | 144.8（143.1–146.7） | 102.2–102.7 |
| 100 ms / 1% | 124.6（123.8–124.8） | 124.0（123.7–124.2） | 102.4–102.6 |
| 200 ms / 0.01% | 111.6（111.5–111.7） | 111.3（110.6–111.9） | 202.3–202.8 |
| 200 ms / 0.1% | 81.8（81.7–82.0） | 82.3（81.7–82.4） | 202.3–202.9 |
| 200 ms / 1% | 65.6（65.6–65.7） | 65.6（65.6–65.9） | 202.3–202.7 |

- `auto` 在全部 6 个条件选 QUIC（`server_transport=Both`、
  `auto_bbr=false`，握手丢包 0），吞吐与显式 QUIC 相当。
- 资源与错误：QUIC/auto 发送端 CPU 约 65–121%、接收端约 53–170%；
  峰值 RSS 发送端约 54–56 MiB、接收端约 38–62 MiB；UDP 错误为 0。

### 10.7 WAN 反向老内核 TCP+CUBIC

| 条件 | 类别 | n | 吞吐 MiB/s | wall (s) |
|---|---|---:|---:|---:|
| 100 ms / 0.01% | fast | 3 | 135.5（132.5–170.8） | 79.1（中位） |
| 200 ms / 0.01% | fast | 3 | 64.6（63.0–93.4） | 163.2（中位） |
| 100 ms / 0.1% | slow | 1 | 8.4 | 1220.6 |
| 100 ms / 1% | slow | 1 | 1.8 | 5547.7 |
| 200 ms / 0.1% | slow | 1 | 5.6 | 1827.8 |
| 200 ms / 1% | slow | 1 | 1.0 | 9833.6 |

fast 为 1 warmup + 3 measured，slow 为 1 warmup + 1 measured；所有行
`rc=0`、size/SHA 通过。与同条件 QUIC 对比：0.01% 下 CUBIC 为 QUIC 的
92%（D100）和 58%（D200）；0.1% 下为 5.7%（D100）和 6.8%（D200）；
1% 下为 1.4%（D100）和 1.5%（D200），即高丢包下落后约 1–2 个数量级。

### 10.8 观测与解释

1. **v0.9.0 一次性路径无 LAN/WAN 正向回归**：LAN 默认 TCP/`auto` 与
   v0.3.0 基线相差 ≤0.1%，QUIC N=1 在 -1.1% 到 +2.9% 内；WAN 正向
   除 D200/P1 QUIC 的 -6.5% 外均在 ±4% 内。
2. **LAN 扩展扫描方向不对称与老内核接收端有关**：QUIC N8 反向（老内核
   发送、新内核接收）达到 1080.4 MiB/s、接近线速，正向（新内核发送、
   老内核接收）为 609.5 MiB/s 且接收端出现百万级 `UdpRcvbufErrors`；
   与老内核 UDP 栈限制的既有观测一致。默认仍为 N=1，不据扩展扫描改默认。
3. **`auto` 的策略在混合内核两端均得到验证**：有 BBR 的新内核发送端直接
   选 TCP+BBR；无 BBR 的老内核发送端 LAN 通过 RTT 探测选 TCP、WAN 反向
   全部以约 102/202 ms RTT 选 QUIC，且 `auto` 与显式 QUIC 吞吐一致。
4. **老内核 CUBIC 的 WAN 代价**：1% 丢包下 TCP+CUBIC 仅 1.0–1.8 MiB/s，
   与同条件 QUIC（65.6–124.6）相差约 65–69 倍；0.1% 下相差约 15–17 倍。
   这验证了“WAN 默认要求发送端 BBR，老内核由 `auto` 选 QUIC”的产品边界。
5. **错误与清理**：除 LAN 正向 QUIC 多连接和烟测 N8 的接收端
   `UdpRcvbufErrors` 外，其余 UDP 错误为 0；个别 LAN run 有 1 次接口
   `rx_drop`；无失败、超时或残留进程。结束时两端 `/dev/shm` 已清理、
   netem 已恢复。
6. **边界**：仅覆盖 5.4/3.10 混合内核对，未单独做双端新内核的 10GE
   补充；仅测 `tmpfs` 和软件 netem，不含磁盘端到端或真实跨城网络；
   测试的是 v0.9.0 一次性 `server --stdio` 路径，不是常驻 server；未改
   产品代码、默认值或 `auto` 策略。

### 10.9 Raw-data integrity

- 原始结果归档：`experiments/results/m9-hb-10ge-v090-20261225/`
  （共 681 个文件，`SHA256SUMS` 校验通过）。
- 各阶段 `results.csv`、`results.jsonl`、`env.json`、`status.json`、
  逐 run 日志存在；158/158 measured 与 50/50 warmup `rc=0`，
  measured 全部 `size_ok=true`、`sha_ok=true`。
- `queue-status.log` 记录 10 个阶段均 `STAGE_END rc=0`，队列
  2026-12-26T02:44:18Z `QUEUE_END`、02:44:22Z `CLEANUP_DONE`。
- 测试结束后清理两端 `/dev/shm/m9-hb-v090` 和本次
  `/tmp/qsync-hb-HB10V090-*`、sampler 临时文件；远端 raw 目录保留；本地
  归档包含 `raw_notes.md`。

## 11. 10GE v0.9.0 收尾验证（2026-12-26）

在 10GE 环境下线前补充 v0.9.0 常驻 server 最小回归、SSH/SOCKS5 数据通道
实路径和接收端 iptables 端口段验证；不修改产品代码、默认参数或 `auto`
策略。

- **Config / 脚本**：`experiments/configs/m9-hb-10ge-v090-closing.json`
  （继承 `m9-hb-10ge-v090.json` 的 hosts、接口、端口与默认参数，仅覆盖
  常驻最小回归用例）和 `experiments/scripts/run_m9_hb_closing.py`
  （SSH/SOCKS5 与 iptables 检查；SSH 隧道检测同时接受旧的 INFO 消息和
  发布日志中的 `data_path=Ssh`）。原始远端队列包装脚本
  `run_stages_closing.sh`、运行时的合并配置 `config-persistent.json` 与
  脚本副本仍在 `experiments/results/m9-hb-10ge-v090-closing-20261226/`
  随 raw 归档；仓库入口加载后的配置与原始合并配置一致。
- **复现入口**：常驻阶段用 `run_m9_hb.py --remote-exec --cases
  HB10V090C-PERSIST --timeout 2400`；SSH/SOCKS5 与防火墙阶段分别用
  `run_m9_hb_closing.py --stage data-paths` 和 `--stage firewall`，均传
  `--config` 与 `--out-dir`。
- **Raw results**：`experiments/results/m9-hb-10ge-v090-closing-20261226/`
  （`out/{10-persistent,11-ssh-socks5,12-firewall}/`、`closing-status.log`、
  `orchestrator-logs/`、`raw_notes.md`、`SHA256SUMS`）
- **二进制**：v0.9.0 静态 musl（两端一致），SHA-256
  `ef2dd8e95ceb782d8721af4f9792b963bfb68d093595f8d719272d5fb3cfc43b`
- **数据与环境**：与 §10 相同的 5.4.17 UEK（BBR）/3.10.0（CUBIC）混合
  内核对、24 vCPU、MTU 1500、10GE 直连；常驻 server 回归用 10 GiB 非周期
  随机 tmpfs 数据，SSH/SOCKS5 与防火墙验证用 1 GiB 非周期随机 tmpfs 数据；
  WAN 条件为 100 ms/0.1%/10gbit netem。
- **执行方式**：远端全后台队列 2026-12-26T08:38:27Z 启动、
  09:05:45Z 结束（约 27 分 18 秒）：`10-persistent` 1561s、
  `11-ssh-socks5` 45s、`12-firewall` 32s，全部 `rc=0`；
  09:05:48Z 清理完成。

### 11.1 结论摘要

- **常驻 server v0.9.0 最小回归通过**：11 measured（1 次 warmup +
  1 次 measured）全部 `rc=0`、size/SHA 通过，warmup 全部 `rc=0`、
  `size_ok=true`；measured 吞吐相对 §10 一次性 server 差异在
  **-2.1% 到 +1.8%** 内，`auto` 选择与一次性路径一致。
- **SSH/SOCKS5 数据通道通过**：`--data-path ssh` 1 GiB 为
  **165.1 MiB/s**（日志 `data_path=Ssh`，SHA 通过）；通过本机
  OpenSSH `ssh -N -D` 真实 SOCKS5 代理传输 1 GiB 为 **162.7 MiB/s**
  （`data_path=Socks5`，SHA 通过）；SOCKS5 传输在 24.4% 时 kill -9，
  重跑续传复用 **8 chunks（128 MiB）**，最终 **166.8 MiB/s**，SHA 通过、
  无 sidecar。
- **iptables 端口段与 `auto` 回退通过**：接收端临时 DROP
  `41011:41020`（源地址限定为发送端）时，`--data-path direct` 返回
  **rc=4**（`connect r02:41011: connection timed out`，目标未生成）；
  `--data-path auto` 记录
  `direct TCP data connection failed; falling back to SSH data tunnel`
  并回退成功（**165.6 MiB/s**，SHA 通过）；规则保持期间允许端口
  41200 的直连为 **1115.3 MiB/s**（SHA 通过）。规则已删除，
  `iptables -S INPUT` 与测试前完全一致。
- **清理**：两端 `/dev/shm/m9-hb-v090` 已删除（0% 使用）；无残留 qsync
  进程；SSH/SOCKS5 代理已停止；旧 `/tmp/qsync-hb-HB10-*` 临时文件
  （2026-12-16 基线遗留）未触碰。

### 11.2 常驻 server v0.9.0 最小回归（10 GiB）

常驻路径使用 `server --start --transport both --control-socket ...`
和 `send --server-socket ...` 经 SSH attach；每个接收端串行复用同一个
常驻 server，协议/条件之间共用（`server_transport=both`）。每组
1 warmup + 1 measured，单位为 MiB/s：

| 方向/条件 | 协议 | 常驻 v0.9.0 | 一次性 v0.9.0（§10） | 差异 |
|---|---|---:|---:|---:|
| LAN 正向 | tcp | 1120.6 | 1121.0 | -0.04% |
| LAN 正向 | quic | 220.8 | 222.7 | -0.9% |
| LAN 正向 | auto | 1121.0 | 1121.2 | -0.02% |
| LAN 反向 | tcp | 1115.7 | 1115.1 | +0.05% |
| LAN 反向 | quic | 221.8 | 226.5 | -2.1% |
| LAN 反向 | auto | 1114.9 | 1114.6 | +0.03% |
| WAN 正向 D100/P01 | tcp | 188.6 | 188.4 | +0.1% |
| WAN 正向 D100/P01 | quic | 140.8 | 142.6 | -1.3% |
| WAN 正向 D100/P01 | auto | 189.0 | 188.1 | +0.5% |
| WAN 反向 D100/P01 | quic | 147.5 | 146.4 | +0.8% |
| WAN 反向 D100/P01 | auto | 147.4 | 144.8 | +1.8% |

- `auto` 选择：LAN 正向与 WAN 正向选 `Tcp`（`auto_bbr=true`）；LAN
  反向选 `Tcp`（探测 RTT 2.394 ms）；WAN 反向选 `Quic`（探测 RTT
  102.476 ms），均与 §10 一次性路径一致。
- 11 个 measured 的 UDP 错误、接收 `UdpRcvbufErrors` 和接口 `rx_drop`
  全部为 0；warmup 中 WAN 正向 QUIC 一次 127.5 MiB/s 偏低，未计入
  measured 对比。
- 本组每格只有 1 次 measured，属于发布二进制的功能/吞吐 sanity 回归，
  不是重复统计实验。

### 11.3 SSH/SOCKS5 数据通道（1 GiB）

| 测试 | 路径 | 吞吐 MiB/s | rc | size/SHA | 说明 |
|---|---|---:|---:|---|---|
| `ssh-explicit-1gib` | `--data-path ssh` | 165.1 | 0 | 通过/通过 | 日志 `data_path=Ssh`；6.839s |
| `socks5-transfer-1gib` | `--data-path socks5`，本机 OpenSSH `ssh -N -D 127.0.0.1:1080` | 162.7 | 0 | 通过/通过 | 日志 `data_path=Socks5`；6.788s |
| `socks5-kill-resume-1gib` | 同上，kill -9 后无 `--overwrite` 续传 | 166.8 | 0 | 通过/通过 | 24.4% 时 kill（rc=-9），part/meta 存在；复用 8 chunks/128 MiB（共 64 chunks）；无 sidecar |

- 结果 CSV 中 `ssh-explicit-1gib` 的
  `note=ssh_tunnel_detected=False` 是检测字符串未匹配（release 日志
  未输出该 INFO 行）；日志中的 `data_path=Ssh`、165.1 MiB/s 吞吐和
  无直连端口配置均确认实际走 SSH 隧道。raw 归档保留原值未改，仓库
  归档脚本已改为同时识别 `data_path=Ssh`，重跑会记录为 `True`。
- SOCKS5 代理为真实 OpenSSH 动态转发（无认证），接收端无残留 qsync
  进程，测试结束代理进程停止、端口关闭；该吞吐受单条 SSH 转发限制，
  不代表独立 SOCKS5 代理的极限性能。

### 11.4 iptables 端口段与 `auto` 回退（1 GiB）

在接收端临时插入
`INPUT -s <sender-ip> -p tcp --dport 41011:41020 -j DROP`（源地址限定
为发送端，避免阻断 SSH 隧道在接收端 loopback 上的本地转发）；
firewalld 为 inactive，测试前 `iptables -S INPUT` 仅 `-P INPUT ACCEPT`。

| 测试 | 参数 | 结果 |
|---|---|---|
| `firewall-direct-blocked` | `--data-path direct --port-range 41011-41020 --connect-timeout 3s` | **rc=4**，3.428s；`connect r02:41011: connection timed out`；目标未生成，接收端残留进程 0 |
| `firewall-auto-fallback` | `--data-path auto --port-range 41011-41020 --connect-timeout 3s` | **rc=0**，9.8s，**165.6 MiB/s**；日志出现 `falling back to SSH data tunnel`，1 GiB SHA 通过 |
| `firewall-direct-allowed` | 阻断规则保持期间 `--data-path direct --port-range 41200-41200 --connect-timeout 3s` | **rc=0**，1.42s，**1115.3 MiB/s**；1 GiB SHA 通过 |

测试后 DROP 规则已删除，`iptables -S INPUT` 与测试前逐字一致
（`iptables_restored=true`）；接收端无残留 qsync 进程，`/dev/shm`
已清理。

### 11.5 边界与 raw-data integrity

- 本轮补全了 10GE 收尾项；**未做**双端新内核 10GE 测试（老内核节点仅有
  3.10 内核，不做升级/改内核）、跨机 IPv6（两端 eno5 仅 link-local
  地址）、SOCKS5 用户名/密码认证/远端代理/异常场景与独立代理性能基准，
  以及硬件防火墙/云安全组验证（本轮为主机 iptables 端口段验证）。
- 10GE 反向 TCP+CUBIC 慢速点仍保持 1 次 measured（再补 repeats 约需
  9 小时，1% 丢包趋势已明确），未在收尾阶段重跑。
- Raw 归档 `experiments/results/m9-hb-10ge-v090-closing-20261226/`
  共 101 个文件，`SHA256SUMS` 校验通过；`closing-status.log` 记录 3 个
  阶段均 `STAGE_END rc=0`，`QUEUE_END`/`CLEANUP_DONE` 完整；
  `out/12-firewall/logs/iptables-{before,active,after}.txt` 保留规则
  插入前、中、后快照。
- 旧 `/tmp/qsync-hb-HB10-*` 基线临时文件（2026-12-16 遗留）保留未动。
