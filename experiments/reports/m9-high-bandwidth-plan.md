# 高带宽 LAN 与仿真 WAN 测试计划

- **状态**：10GE 阶段已执行（2026-12-16），LAN 双向和 WAN 正向 6 条件
  结果见 [10GE 基线报告](m9-hb-10ge.md)；常驻 server 与一次性 server
  的 10GE 对照也已完成（2026-12-16），见
  [常驻 server 对照报告](m9-hb-10ge-persistent.md)；10GE v0.9.0 混合
  内核补全矩阵（LAN 扩展扫描、WAN 反向/老内核 CUBIC）已于 2026-12-25/26
  完成（158 measured + 50 warmup 全部通过，见
  [10GE 报告](m9-hb-10ge.md) §10）；10GE v0.9.0 收尾验证（常驻 server
  最小回归、SSH/SOCKS5 实路径、iptables 端口段）已于 2026-12-26 完成
  （见 [10GE 报告](m9-hb-10ge.md) §11）；50GE LAN 阶段已完成
  （2026-12-18，常驻单 server 多连接、32 GiB），见
  [50GE 报告](m9-hb-50ge.md)；netem 可行性 v2（2026-12-21）显示 GSO
  流量下 qdisc 可承载约 50Gbps；接收端可行性诊断（2026-12-21）在
  源端口均衡流 + UDP GRO 下取得 47.0Gbps（约 48.4Gbps wire）、0–0.002%
  丢包的干净基线；txdiag（2026-12-21）将原“qdisc 外发送侧突发丢包”
  定位为 A bond slave 叶子 `fq_codel` 的 CoDel AQM（增大 limit/memory
  无效，`target=50ms`/`interval=500ms` 或 `pfifo` 叶子可消除），剩余为
  netem 0.01% GSO 粒度丢包和 B `rx_discards_phy`（0.014–0.019%，
  baseline 0.037–0.076%），且 GSO 丢包粒度仍为 46 个分段，50GE WAN
  正式矩阵暂不启动。2026-12-24 完成 50GE WAN 仿真 6 条件基线与
  leaf/PHY 诊断（`pfifo` leaf、ring 1024、预热；PHY 底噪约
  0.003%–0.018%，GSO 46 分段粒度 max gap 46/92/138）；qsync 产品
  路径 1 GiB/32 GiB 烟测通过，正式 WAN 矩阵启动后按计划中止（完成
  18/18 warmup 和 20/54 measured，保留 partial raw，转入单轮优化探索：
  round 1/2 确认 TCP socket buffer 上限并实现可选
  `--tcp-socket-buffer`，round 3/4 完成 6 条件 8 GiB 产品路径小覆盖，
  P16+BUF32 100/200ms 0.01% 达 2086.8/1200.4 MiB/s；round 5 完成 QUIC
  32 GiB 稳态探索，N4/N8 为 988.2/1110.0 MiB/s，N8 相对 N4 仅 +12.3%、
  仍约 1 GiB/s；round 6 `--inflight-chunks 2` 使 N8 升至 1346.9
  MiB/s（+21.3%）、N4 977.6 持平，N8 接收端 CPU 约 7 核、RSS 约 410
  MiB，详见 50GE 报告 §7.13–§7.16）。
  2026-12-22 完成 50GE LAN 性能优化：profiling、
  mmap 写路径实验（随后因普通磁盘回退移除，恢复 pwrite）、磁盘/tmpfs
  与 checkpoint 对照、存储评估及传输层 bond 自适应流均衡
  （`layer3+4`/未知策略按源端口探测，`layer2+3`/`layer2` 检测后回退）；
  均衡后 FWD-P16 中位 5234.2 MiB/s、slave 约 50/50、REV-P8 +26.4%。
  当前节点无本地 NVMe、磁盘写仅约 0.4–0.6 GB/s，50GE 存储到存储测试
  后续需 NVMe 节点。WAN 反向/老内核 CUBIC 慢速点、10GE 扩展扫描已于
  2026-12-25/26 由 10GE v0.9.0 混合内核补全矩阵完成（见下）；200GE 阶段
  待执行。2026-12-24 16 小时矩阵已补齐 50GE WAN 默认/调优
  正式矩阵与 LAN 全量回归（183 measured + 61 warmup 全部通过，见 50GE
  报告 §7.17）；2026-12-25 完成 P1/P1B/P2 最小验证、C2 写路径产品化、
  50GE 最小回归和 commit 流水线真实磁盘 A/B（报告 §7.18–§7.20），
  50GE NVMe 存储到存储测试仍未执行；
  50GE/LAG/NVMe/多常驻 server 并发等环境专项暂不启动，等环境或硬件
  可用且需求明确后再评估（见 [路线图](../../docs/roadmap.md) §10.5）。
- **10GE 执行入口**：`experiments/configs/m9-hb-10ge.json`、
  `experiments/scripts/run_m9_hb.py`；使用 v0.3.0 发布二进制、10 GiB
  非周期随机 tmpfs 数据和一次性 `server --stdio` 路径；WAN 正向沿用
  W1-0 的 `netem ... rate 10gbit` 约定。v0.9.0 补全矩阵见
  `experiments/configs/m9-hb-10ge-v090.json`；收尾验证见
  `experiments/configs/m9-hb-10ge-v090-closing.json` 和
  `experiments/scripts/run_m9_hb_closing.py`（报告 §10、§11）。
- **50GE 执行入口**：`experiments/configs/m9-hb-50ge.json`、
  `experiments/scripts/run_m9_hb.py`；使用 HEAD `5cd8678` 静态 musl、
  32 GiB 非周期随机 tmpfs 数据、常驻单 server `--transport both` 串行
  复用（QUIC N=4/8/16 按 N 分组启动）、CPU 绑定到 NIC 所在 NUMA，测试
  期间临时将 bond `xmit_hash_policy` 设为 `layer3+4` 并在结束后恢复。
- **目标**：围绕 10 GiB 以上单文件传输，验证 qsync 在 10GE/50GE/200GE LAN
  以及仿真 WAN 条件下的基线、扩展性和通用性。
- **范围边界**：小文件不作为优化或验收场景；1 GiB 只用于开发短测和快速
  烟测，不进入正式性能结论。
- **代码边界**：正式测试开始前不修改 qsync 产品代码和默认参数；先使用现有
  发布二进制跑基线，只准备实验配置和 harness。若基线表明窗口、连接数、
  checkpoint/ACK 或内存预算成为上限，再另行提出产品改动。

## 1. 测试前检查清单

### 1.1 硬件与拓扑

- 两端主机分别具备 2×25GE（绑定为 50GE）或 2×100GE（绑定为 200GE）的
  测试端口；两级测试使用独立链路，不干扰现有 10GE 基线。
- 确认 NIC 型号、驱动、固件、PCIe 带宽、NUMA 位置、CPU 核数和内存容量。
- 确认交换机支持对应的 25/100G 端口、LACP LAG 和基于 `layer3+4` 的哈希；
  若使用 Jumbo Frame，交换机与两端 MTU 必须一致。
- 确认测试文件可放入 `tmpfs` 或有足够快的本地存储；200GE 测试尤其需要
  提前评估内存和文件空间。
- 确认测试 bond 之外有独立的管理/SSH 路径或控制台，修改网络配置不会断开
  管理连接。

### 1.2 bonding 与网络栈

- 使用独立测试 bond 接口，推荐 `802.3ad`（LACP），`xmit_hash_policy`
  使用 `layer3+4`，并设置合理的 `miimon` 和 `lacp_rate`。
- 单条流通常只走一条 slave，单流上限为 25GE 或 100GE；多流聚合需要确认
  不同连接的 L3/L4 哈希确实分散到两条 slave。
- 统一 MTU（1500 或 9000），记录并验证两端和交换机的实际配置。
- 保存并准备回滚：ring buffer、RSS 队列、IRQ affinity、`ethtool -K` offload
  （TSO/GSO/GRO/UDP GSO/GRO）、`rmem_max`/`wmem_max`、UDP socket buffer、
  CPU governor。
- LAN 测试不启用 netem；WAN 测试的 netem 只挂在发送端 egress，用例之间
  必须清理，并保存原始 qdisc 状态用于恢复。

### 1.3 链路基线

- 用 iperf3 测量单流、8 流、32 流和正反向吞吐，同时记录每 slave 字节数、
  CPU/softirq 使用率和链路错误统计。
- 验证单流与多流差异，确认聚合带宽的真实上限。
- 做一次 slave 故障/恢复检查，确认 bond 状态和连接恢复行为。
- 50GE/200GE 的 WAN 仿真必须先单独验证 netem/qdisc 能否维持目标速率；
  如果软件 qdisc 先成为瓶颈，不能把结果当作网络或 qsync 的结论。

### 1.4 测试数据与执行记录

- 文件规模：
  - 1 GiB：开发短测和功能烟测，不用于正式性能结论。
  - 10 GiB：10GE LAN、10GE WAN 主矩阵，以及 50/200GE 的正确性烟测。
  - 50GE：建议 32–64 GiB 作为性能测试文件。
  - 200GE：建议至少 100 GiB，或按预计吞吐保证运行时间达到 5–10 秒；
    具体大小取决于可用内存和 `tmpfs` 容量。
- 先测 `tmpfs` 隔离网络/协议开销，再测磁盘端到端；正确性/续传测试使用
  非零随机数据，避免全零数据掩盖位置错误。
- 每次测试前清理测试机 `/dev/shm/` 中本轮临时数据；不覆盖用户已有的测试
  数据或原始结果。
- 记录二进制 SHA、配置、内核、MTU、offload、bond 状态、netem 参数、运行
  命令、CPU/RSS、线程数、每 slave/每连接统计、退出码和 SHA 校验结果。
- 预计运行超过 3 分钟的实验通过远端后台队列执行，不同步等待；本计划中的
  具体主机名、接口名、地址和网卡型号等执行细节不写入仓库。

## 2. 文件大小与时间预算

按理论线速估算（实际以链路基线和 qsync 结果为准）：

| 链路 | 理论线速 | 10 GiB 预计时间 | 建议正式测试文件 |
|---|---:|---:|---:|
| 10GE | 约 1.25 GB/s（约 1192 MiB/s） | 约 9 秒 | 10 GiB |
| 50GE | 约 6.25 GB/s（约 5960 MiB/s） | 约 1.7 秒 | 32–64 GiB（线速约 5–11 秒） |
| 200GE | 约 25 GB/s（约 23842 MiB/s） | 约 0.43 秒 | ≥100 GiB（线速约 4–9 秒），或保证预计吞吐下 ≥5–10 秒 |

结论：**10 GiB 对 10GE 主矩阵足够；对 50GE 偏短；对 200GE 太短**。1 GiB
只保留为开发短测；正式矩阵中的 200GE 不能只用 10 GiB 宣称稳态性能。

## 3. 测试矩阵草案

### 3.1 通用参数

- 协议：`tcp`、`quic`、`auto`。
- 默认参数保持产品默认：TCP `parallel=8`；QUIC `quic_connections=1`、
  `parallel=8`。
- 扩展扫描仅在实验中使用现有 CLI 参数，不修改默认值：
  - TCP：`parallel=1/8/32`。
  - QUIC：`connections=1/4/8/16`，配合 `parallel=32`（受现有
    `quic_connections <= parallel <= 32` 上限约束）。
- 重复：每个配置 1 次丢弃的 warm-up，加 3 次测量；不同协议/配置尽量
  轮换或交错执行，报告中位数和 min/max。
- 方向：LAN 正向和反向都测；WAN 先覆盖正向，再补反向及不同内核端组合。
- 记录 `auto` 实际选择的 transport，不能只记录最终吞吐。

### 3.2 LAN 矩阵（无 netem）

| 维度 | 取值 |
|---|---|
| 链路带宽 | 10GE、50GE、200GE |
| 协议 | `tcp`、`quic`、`auto` |
| 连接配置 | 默认配置；50/200GE 增加 TCP/QUIC 多连接扩展扫描 |
| 方向 | 正向、反向 |
| 文件 | 10GE 用 10 GiB；50GE 用 32–64 GiB；200GE 按第 2 节确定，优先 ≥100 GiB |
| 主要观测 | 吞吐、wall time、退出码、文件大小/SHA、CPU/RSS、线程数、每 slave 字节数、RSS/IRQ、offload 与 UDP 统计、实际 transport |

重点关注：50GE/200GE 下单连接 QUIC、固定连接/流窗口、最大连接数/并发数、
checkpoint/ACK 和内存预算是否成为上限。

### 3.3 仿真 WAN 矩阵

| 维度 | 取值 |
|---|---|
| 时延 | 100 ms、200 ms |
| 丢包率 | 0.01%、0.1%、1% |
| 条件组合 | 2 × 3 = 6 个条件 |
| 基础链路 | 先在 10GE 上完整覆盖；50GE 在 netem 可行性确认后扩展；200GE 暂不纳入承诺矩阵 |
| 协议 | `tcp`、`quic`、`auto` |
| 连接配置 | 默认参数为主；另测 QUIC 多连接（4/8）和 TCP `parallel=8/32` 作为扩展项 |
| 方向 | 正向为主；反向覆盖不同内核发送端/接收端组合 |
| 文件 | 10GE WAN 用 10 GiB；高带宽 WAN 按运行时间要求放大 |
| 主要观测 | 完成率、吞吐、wall time、握手 RTT/丢包、`auto` 选择与回退、超时/重连后的续传、CPU/RSS、UDP 错误和 netem/qdisc 统计 |

说明：200GE × 200 ms 的理论 BDP 约为 5 GB/方向，明显超过当前内存预算和
QUIC 窗口；在高带宽 WAN 上直接使用软件 netem 也可能先受 qdisc/CPU 限制。
因此 200GE WAN 需要硬件损伤/流控条件和单独的产品架构评估，不能仅靠绑定
端口得到结论。

### 3.4 执行阶段

1. **烟测**：1 GiB，验证 bond、MTU、二进制部署、netem 清理和 SHA 校验
   （2026-12-16 完成，9/9 通过）。
2. **10GE 基线**：10 GiB，完成 LAN 与完整 WAN 6 条件矩阵，确认现有产品基线
   （2026-12-16 完成 LAN 双向与 WAN 正向 6 条件；WAN 反向/老内核 CUBIC 和
   10GE 扩展扫描已于 2026-12-25/26 由 v0.9.0 混合内核补全矩阵完成，
   158 measured + 50 warmup 全部通过；结果见 [10GE 报告](m9-hb-10ge.md)
   和 §10）。
3. **50GE 扩展**：先做链路/iperf3 基线和 netem 可行性，再跑 qsync LAN 矩阵，
   使用 32–64 GiB 文件；按结果决定是否补 WAN 条件。2026-12-18 完成
   32 GiB LAN 矩阵（常驻单 server 多连接），结果见
   [50GE 报告](m9-hb-50ge.md)；netem v2（2026-12-21）显示 GSO 流量下
   qdisc 可承载约 50Gbps；接收端可行性诊断（2026-12-21）在源端口均衡
   流 + UDP GRO 下取得 47.0Gbps（约 48.4Gbps wire）、0–0.002% 丢包的
   无 netem 基线；txdiag（2026-12-21）将发送侧突发丢包定位为 A bond
   slave 叶子 `fq_codel` CoDel AQM（bigfq 无效，aqmoff/pfifo 可消除），
   剩余 netem 0.01% GSO 粒度丢包 + B `rx_discards_phy`（0.014–0.019%，
   baseline 0.037–0.076%），GSO 丢包粒度为 46 个分段，50GE WAN 正式
   矩阵暂不启动。2026-12-22 完成 50GE LAN 性能优化与 bond 自适应流
   均衡（`layer3+4`/未知策略按源端口探测，`layer2+3`/`layer2` 回退；
   见 [50GE 报告](m9-hb-50ge.md) §7）；当前节点存储写仅约
   0.4–0.6 GB/s、无本地 NVMe，50GE 存储到存储测试需先切换到受支持的
   NVMe 环境。截至 2026-12-22，50GE 完整实验矩阵未完成：优化后仅重跑
   TCP 流均衡子集，未重跑完整 LAN 矩阵，50GE WAN 正式矩阵和 NVMe 存储
   到存储测试未做；2026-12-24 已完成 50GE WAN 6 条件仿真基线
   （`m9-hb-50ge-wan-sim-20261224/`，报告 §7.10）和 qsync 1 GiB/32 GiB
   烟测（报告 §7.11），正式前向矩阵已启动并按计划中止（保留 20 行
   measured partial raw，转入单轮优化探索）；
   50GE/LAG/NVMe/多常驻 server 并发等环境专项暂不启动。
4. **200GE 基线**：先确认硬件、内存/大文件与链路基线；使用尽可能大的测试
   文件跑 LAN 基线。若确认受 P5、窗口或并发架构限制，再另行立项改造。
5. **结果复测与收敛**：只对稳定复现的瓶颈做产品改动；改动后必须回归
   10GE、50GE/200GE LAN 和已覆盖的 WAN 条件，不能以牺牲通用性换取单一
   环境数字。

## 4. 正式测试前待细化项

- 10GE 阶段已细化为 `m9-hb-10ge.json`/`run_m9_hb.py` 并完成 LAN 双向与
  WAN 正向；10GE 扩展扫描和 WAN 反向/老内核 CUBIC 已于 2026-12-25/26
  完成（`m9-hb-10ge-v090.json`）；以下条目主要针对 50GE/200GE 阶段。
- 硬件/交换机实际能力盘点和 LACP、MTU、哈希配置命令。
- bond 接口发现、netem 端口过滤和每 slave/网卡统计的 harness 适配。
- 测试文件大小和生成/校验方式（受 `tmpfs` 容量约束）。
- 50GE/200GE 下 netem 可行性实测结果：2026-12-18 初测使用 4 个 UDP
  iperf3 进程无 netem 1.29 GiB/s、加 netem 0.39 GiB/s，未通过；2026-12-21
  v2 用自写 UDP GSO 生成器（16 进程、64.4KB GSO 包拆 46×1400B）验证
  `netem delay 100ms loss 0.01% limit 1000000 rate 50gbit` 在 qdisc 层
  可承载约 50Gbps（发送 51.6Gbps、qdisc 约 50Gbps、87 丢弃）；同日
  接收端诊断（`m9-hb-50ge-rxdiag-20261221/`）在源端口均衡流 + UDP GRO
  下取得无 netem 47.0Gbps（约 48.4Gbps wire）、0–0.002% 丢包基线；
  txdiag（`m9-hb-50ge-txdiag-20261221/`）进一步确认原发送侧/链路
  突发丢包来自 A bond slave 叶子 `fq_codel` 的 CoDel AQM
  （`drop_overlimit=0`/`drop_overmemory=0`；增大缓冲仍丢 230 skb，
  `aqmoff`/`pfifo` 叶子为 0），逐项账目闭合；剩余为 netem 0.01% 的
  GSO 46 分段丢包（低速率验证 506 分段=11×46）和 B `rx_discards_phy`
  （0.014–0.019%，baseline 0.037–0.076%）。2026-12-24 完成 6 条件
  仿真基线（`pfifo` leaf、ring 1024、预热）：100/200ms × 0.01%/0.1%/1%
  均可运行，总丢包约为 netem 注入 + B 端约 0.003%–0.018% PHY 底噪，
  GSO 粒度 max gap 46/92/138；仿真基线可用，PHY 底噪和 GSO 粒度
  作为环境限制单列，不继续做 NIC 专项调参；2026-12-24 qsync 产品
  路径 1 GiB/32 GiB 烟测通过，正式前向矩阵已启动并按计划中止
  （`m9-hb-50ge-wan.json`，保留 20 行 measured partial raw，转入单轮
  优化探索）；200GE 尚未评估。
- 各阶段预注册的判定/停止条件，以及原始结果目录和报告命名。

## 5. 后续工作候选与 16 小时矩阵（2026-12-24）

50GE WAN QUIC `--inflight-chunks 2` 探索（50GE 报告 §7.16）之后，候选
工作按“通用工具功能优先、避免单一环境过度优化”的原则分为三类；默认值
暂不修改。

### 5.1 独立实验（不改产品默认）

- **opt7：QUIC N8 `--inflight-chunks 4`**：32 GiB、100 ms/0.01%/50gbit，
  对照 opt6 N8 的 1346.9 MiB/s，观察超过 inflight=2 后的收益以及接收端
  CPU/RSS、UDP rcvbuf 错误是否恶化。
- **两端 QUIC UDP buffer 128 MiB**：针对 opt6 的 recv UDP rcvbuf 错误
  2345、接收端 CPU 696.5% 和 RSS 409.7 MiB；需扩展实验脚本的常驻
  server 启动参数透传（实验脚本改动，不是产品代码）。
- **TCP P32+BUF32 32 GiB 稳态**：opt3/4 只有 8 GiB、P16；验证 TCP 在
  50GE WAN 稳态下是否还能高于 2086.8 MiB/s。
- **QUIC N8 `chunk=16MiB` + `inflight=2`**：探索 chunk 与窗口匹配，优先级
  低于 opt7。

### 5.2 产品功能候选（默认不变、通用能力）

- **可配置 QUIC 流控窗口**：例如 `--quic-window SIZE`，显式调整每连接/
  每 stream flow-control window，默认保持 32 MiB/8 MiB，并纳入
  `--memory-limit` 约束。依据：opt6 N8 仅为 32 MiB/conn 窗口理论上限
  2560 MiB/s 的 53%。
- **C2 `O_DIRECT` 写路径产品化（2026-12-25 已完成）**：已把
  `QSYNC_WRITE_MODE=c2` 原型做成显式 CLI `--write-mode buffered|direct`
  （默认 buffered），对 tmpfs/不支持直接 I/O 的文件系统和不支持的对齐
  场景自动回退；数值形式窗口参数和自动探测不提供。已有 NVMe/XFS 提升约
  276–292%、ext4 约 174–198%、tmpfs 无可见回退证据（50GE 报告 §7.9），
  产品路径 8 GiB 验证通过（XFS direct 相对 buffered +229.7%–248.1%、
  ext4 +179.1%–206.4%，tmpfs 回退且 -0.0%），详见报告 §7.19 和
  `experiments/results/m9-nvme-c2-product-20261225/`；C1 原型已移除。
- **接收端 commit 流水线（2026-12-25 已完成验证，保留）**：`receiver.rs`
  已有将 `fdatasync`/commit 等待与下一 chunk 重叠的实现。2026-12-25 独立
  NVMe 8 GiB A/B（XFS/ext4、P8、buffered/direct，current vs 同一 HEAD
  仓库外关闭流水线的 control）全部通过：buffered 模式 XFS 1944.3 vs
  1436.7 MiB/s（+35.3%）、ext4 1191.1 vs 1058.0 MiB/s（+12.6%），
  direct 模式基本无差异（0.0%/+0.7%）；保留当前流水线，不改默认值和
  checkpoint。详见 50GE 报告 §7.20 和
  `experiments/results/m9-nvme-pipeline-ab-20261225/`。
- **暂不推荐**：修改 TCP socket buffer 默认值或自动探测；QUIC 自动连接数/
  自动调参。保持当前“显式选项、默认保持通用行为”的边界。

### 5.3 平台级实验矩阵

- **50GE WAN 6 条件正式矩阵**：100/200 ms × 0.01%/0.1%/1%，32 GiB，
  `tcp/quic/auto`，3 repeats + warmup；需先冻结最终推荐参数（TCP
  P16+BUF32、QUIC N8+推荐 inflight/窗口），补齐原中止的正式矩阵。
- **50GE LAN 全量回归**：优化后只重跑过 TCP 流均衡子集（21+21 measured），
  原 39/39 是优化前基线；重跑确认 `flow_balance` 对 TCP/QUIC/`auto` 的
  LAN 结果无系统性回退。
- **10GE 扩展/反向/老内核矩阵**：已完成（2026-12-25/26，v0.9.0 混合
  内核补全矩阵，158 measured + 50 warmup 全部通过；LAN 扫描 QUIC N4/N8、
  TCP P1/P32，WAN 反向 quic/auto 与老内核 CUBIC 全部覆盖；raw 见
  `experiments/results/m9-hb-10ge-v090-20261225/`，结果见
  [10GE 报告](m9-hb-10ge.md) §10）。
- **50GE NVMe 存储到存储 / 200GE**：当前节点无本地 NVMe（磁盘写入仅约
  0.4–0.6 GB/s），200GE 缺少环境，暂不可做。

### 5.4 2026-12-24 16 小时后台矩阵（已完成）

利用约 16 小时空窗口，在远端后台队列执行以下阶段；各阶段独立记录
status/log，单阶段失败后继续下一阶段。总规模约 183 measured + 61 warmup，
预计 11–13 小时：

| 阶段 | 内容 | 规模 | 预计 |
|---|---|---:|---:|
| A | opt7 调优小矩阵：100 ms/0.01%，32 GiB；QUIC N8 `parallel=32` `inflight=2/4` × UDP buffer 64/128 MiB（两端）+ TCP `parallel=16/32` + `--tcp-socket-buffer 32MiB`；warmup 1 + repeat 3 | 18 measured + 6 warmup | 45–60 分钟 |
| B1 | WAN 调优 TCP/auto 6 条件：`parallel=16` + `--tcp-socket-buffer 32MiB`；warmup 1 + repeat 3 | 36 + 12 | 1.5–2 小时 |
| B2 | WAN 调优 QUIC 6 条件：N8 `parallel=32`、UDP buffer 64 MiB，`inflight=2/4` 两臂；warmup 1 + repeat 3 | 36 + 12 | 1.5–2 小时 |
| C | 50GE WAN 默认正式矩阵：`m9-hb-50ge-wan.json`，6 条件 × `tcp/quic/auto`；warmup 1 + repeat 3 | 54 + 18 | 6–7 小时 |
| D | 50GE LAN 全量回归：`m9-hb-50ge.json` LAN/扫描子集；warmup 1 + repeat 3 | 39 + 13 | 约 1 小时 |

- 新增调优矩阵配置 `experiments/configs/m9-hb-50ge-wan-tuned-tcp.json`
  （Phase B1）和 `experiments/configs/m9-hb-50ge-wan-tuned-quic.json`
  （Phase B2）；Phase A 使用运行时配置；Phase C/D 使用现有配置。
- `run_m9_hb.py` 增加常驻 server 侧 `--quic-udp-buffer` 配置透传（默认
  仍为 64 MiB），用于 Phase A 的两端 128 MiB 对比。
- **完成情况**：2026-12-24T06:35:07Z 启动、16:40:02Z 完成（约 10 小时
  05 分），六阶段（A1 12+4、A2 6+2、B1 36+12、B2 36+12、C 54+18、
  D 39+13）全部 `rc=0`；合计 183 measured + 61 warmup，全部
  `size_ok=true`，measured 全部 `sha_ok=true`。raw 已归档到
  `experiments/results/m9-hb-50ge-wan-16h-20261224/`（含各阶段 `out/`、
  config、orchestrate/runner/leaf 脚本、`raw_notes.md`、`SHA256SUMS`）；
  环境恢复与清理已复核。结果与分析见
  [m9-hb-50ge.md](m9-hb-50ge.md) §7.17 和 §8。
- **主要结果**：
  - A1 opt7：QUIC N8 `inflight=2/4` × UDP 64/128 MiB 四臂均约
    1348–1360 MiB/s；`inflight=4` 无收益，UDP 128 MiB 消除 rcvbuf 错误
    但无吞吐提升，N8 平台约 1.35 GiB/s。
  - A2：TCP P16+BUF32 稳态 2637.4 MiB/s，优于 P32 2191.9。
  - B1：WAN 调优 TCP/auto 6 条件 884.7–2643.9 MiB/s（`auto` 全部选
    TCP+BBR），相对默认 TCP 提升 12.48–16.42×。
  - B2：WAN 调优 QUIC N8+I2 6 条件 578.4–1358.7 MiB/s（`inflight=4`
    基本持平），相对默认 QUIC 提升 5.31–7.67×；调优 TCP 高 1.53–1.93×。
  - C：默认 WAN 6 条件正式矩阵完成；默认 QUIC N1 全条件高于 TCP P8，
    `auto` 等于默认 TCP。
  - D：LAN 全量回归完成；TCP REV +13.9%、FWD +1.8%、P8 +15.4%，但
    QUIC N8/N16 -8.7%/-12.6%、TCP P32 -6.0% 相对旧二进制需 A/B 复核。
- **对 §5.1–§5.3 的更新**：§5.1 的 opt7（inflight=4）和 UDP 128 MiB
  已证伪、TCP P32+BUF32 稳态低于 P16，QUIC chunk16 未运行并降优先级；
  §5.2 的 QUIC 流控窗口仅在继续提升 QUIC 时做有界窗口实验后再决定是否
  产品化，C2 产品化与 commit 流水线真实磁盘验证保留为后续通用功能，
  TCP socket buffer 默认/自动探测与 QUIC 自动调参继续不改；§5.3 的
  50GE WAN 正式矩阵和 LAN 全量回归已完成，10GE 扩展/反向/老内核随后于
  2026-12-25/26 完成（见下条），NVMe 存储到存储和 200GE 受环境限制暂
  不可做。
- **2026-12-25 最小验证补充（已完成）**：按“最小数据 → 原型验证 →
  通过后再改产品代码”执行，不重跑完整矩阵，默认值/`auto` 不变。
  - P1/P1B LAN 回归 A/B（16 GiB 三 case + 32 GiB QUIC N8/N16，old/new
    各 warmup 1 + measured 1–2）：new/old 差异 -1.5%/-3.9%/+0.4% 与
    -1.5%/+0.8%，未复现 D 的 -8.7%/-12.6%，当前默认路径无代码回归，
    无需修改产品代码；本会话 QUIC 绝对吞吐（约 1.24–1.37 GiB/s）低于
    12-18/D，属会话/节点状态差异。raw：
    `experiments/results/m9-hb-50ge-p1-lan-ab-20261225/`、
    `...-p1b-lan-32g-ab-20261225/`。
  - P2 QUIC 流控窗口原型（仓库外 `QSYNC_QUIC_WINDOW_MIB`，100ms/0.01%/
    50gbit、16 GiB、N8 P32 inflight=2）：窗口 32/8/32、64/16/64、
    128/32/128 MiB 的 measured 中位数为 1294.4/1176.1/1171.3 MiB/s，
    放大窗口无收益且内存/UDP rcvbuf 错误增加；冻结 QUIC 调参，不新增
    `--quic-window`，推荐 N8+`parallel=32`+`inflight=2`。raw：
    `experiments/results/m9-hb-50ge-p2-quic-window-20261225/`。
  - P3 文档：显式高 BDP 调优用法已写入 `docs/user-guide.md`（TCP
    `parallel=16`+`--tcp-socket-buffer 32MiB`；QUIC
    `--quic-connections 8`+`parallel=32`+`--inflight-chunks 2`），默认
    保持不变；C2 `O_DIRECT` 产品化与 commit 流水线真实磁盘验证保留为
    后续通用功能。详见 [m9-hb-50ge.md](m9-hb-50ge.md) §7.18 和 §8。
- **2026-12-25 50GE 最小回归与 commit 流水线 A/B（已完成）**：
  - 50GE 当前二进制（N8/`parallel=32`/inflight2 等显式调优）5 次
    measured 全部 `rc=0`/size/SHA 通过：LAN 默认 TCP 3191.0、LAN 调优
    QUIC 1244.6、LAN 调优 TCP P16+BUF32 direct 回退 2846.6、WAN 调优
    TCP 2669.7、WAN 调优 QUIC 1363.4 MiB/s；WAN 与 16h 基线一致，
    tmpfs direct 回退日志 `requested_write_mode=direct` /
    `effective_write_mode=buffered` / “used buffered I/O”告警验证通过
    （`lan-direct` phase 因测试脚本未剥离 ANSI 颜色码被标失败，属误报）。
    raw：`experiments/results/m9-hb-50ge-r1-20261225/`。
  - commit 流水线 NVMe 8 GiB A/B：XFS buffered 1944.3 vs 1436.7
    （+35.3%）、ext4 buffered 1191.1 vs 1058.0（+12.6%）；direct
    XFS 6847.4 vs 6844.7（0.0%）、ext4 3351.1 vs 3326.3（+0.7%）；
    全部 32 行通过，保留流水线。raw：
    `experiments/results/m9-nvme-pipeline-ab-20261225/`。
  - 后续：不再启动新优化方向；10GE 扩展/反向/老内核补全矩阵已于
    2026-12-25/26 完成，50GE NVMe 存储到存储和 200GE 受环境限制暂不启动。
    详见 [m9-hb-50ge.md](m9-hb-50ge.md) §7.20 和 §8。
- **2026-12-25/26 10GE v0.9.0 混合内核补全矩阵（已完成）**：v0.9.0 发布
  二进制、10 GiB 非周期随机 tmpfs 数据、一次性 `server --stdio` 默认参数
  （`--write-mode buffered`），5.4.17 UEK（BBR）与 3.10.0（CUBIC）混合
  内核对；10 个后台阶段、约 15 小时 58 分，**158 measured + 50 warmup
  全部 `rc=0`、size 通过，158 measured 全部 SHA-256 通过**。
  LAN 默认 TCP/`auto` 正向 1121.0/1121.2、
  反向 1115.1/1114.6，QUIC N1 222.7/226.5；LAN 扫描 TCP P1/P32
  891.5/1121.1（正向）、1086.7/1119.0（反向），QUIC N4/N8
  500.0/609.5（正向）、701.1/1080.4（反向）；WAN 正向 TCP+BBR
  202.9/188.4/128.8/97.2/85.7/56.2、QUIC 169.9/142.6/108.4/97.3/83.1/
  58.8，`auto` 全选 TCP+BBR；WAN 反向 `auto` 全选 QUIC、`quic`/`auto`
  65.6–147.8；老内核 CUBIC 反向快速点 D100/P001 135.5、D200/P001 64.6，
  慢速点 D100/P01 8.4、D100/P1 1.8、D200/P01 5.6、D200/P1 1.0 MiB/s。
  raw：`experiments/results/m9-hb-10ge-v090-20261225/`；配置
  `experiments/configs/m9-hb-10ge-v090.json`；详见
  [m9-hb-10ge.md](m9-hb-10ge.md) §10。
- **2026-12-26 10GE v0.9.0 收尾验证（已完成）**：在 10GE 环境下线前补充
  三阶段后台队列（约 27 分 18 秒，全部 `rc=0`）：
  (1) 常驻 server 最小回归 11 measured + 11 warmup（LAN 正反向
  `tcp/quic/auto`、WAN 正向 D100/P01 `tcp/quic/auto`、WAN 反向
  `quic/auto`，10 GiB），与一次性差异 -2.1%～+1.8%，`auto` 选择一致；
  (2) `--data-path ssh` 1 GiB 165.1 MiB/s；本机 OpenSSH `ssh -N -D`
  真实 SOCKS5 代理 1 GiB 162.7 MiB/s，24.4% kill -9 后续传复用 8 chunks、
  166.8 MiB/s，均 SHA 通过；
  (3) 接收端 iptables 临时 DROP `41011:41020`（限发送端源地址）时
  `--data-path direct` rc=4 超时、`--data-path auto` 回退 SSH 成功
  165.6 MiB/s、允许端口 41200 直连 1115.3 MiB/s，规则删除且 INPUT 恢复
  基线。未做/受限：双端新内核 10GE（老内核节点仅 3.10）、跨机 IPv6（仅
  link-local）、SOCKS5 认证/远端/异常/独立代理基准、硬件防火墙/云安全组；
  10GE CUBIC 慢速点保持 n=1。raw：
  `experiments/results/m9-hb-10ge-v090-closing-20261226/`（101 文件，
  `SHA256SUMS` 通过）；详见 [m9-hb-10ge.md](m9-hb-10ge.md) §11。
