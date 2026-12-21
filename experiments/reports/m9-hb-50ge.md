# M9 高带宽 50GE 基线报告（常驻单 server 多连接路径）

日期：2026-12-18（UTC）；接收端可行性诊断补充 2026-12-21（UTC）
状态：50GE LAN 阶段完成；使用常驻单 server、多连接/多会话复用路径，
32 GiB 非周期随机 tmpfs 数据；netem 可行性 v2 和接收端可行性诊断
（2026-12-21）完成：源端口均衡流 + UDP GRO 的无 netem 接收基线达到
47.0Gbps（约 48.4Gbps wire）且丢包 0–0.002%；但 netem delay/rate
流量下仍存在 qdisc 之外约 0.03–0.2%（47Gbps 报价）和约 2.2%
（52Gbps 报价）的发送侧/链路损失，GSO 丢包粒度仍为 46 个分段；
50GE WAN 正式矩阵仍未启动；未修改产品代码或默认参数。

- **Config**：`experiments/configs/m9-hb-50ge.json`（占位主机 `node_a`/
  `node_b`，不记录实际部署细节；本阶段采用
  `server_mode=persistent`、`persistent_transport_mode=both`；实际主机端点、
  工作目录和 CPU affinity 由未入库的本地 override 提供）
- **Runner**：`experiments/scripts/run_m9_hb.py`（本阶段新增 persistent
  `both` 单 server 分组、多 QUIC 连接分组、bond slave 统计与
  `xmit_hash_policy` 临时设置/恢复、CPU affinity、OpenSSL SHA-256、
  并行源文件生成和 `verify_runs` 支持）
- **Raw results**（均不入库）：
  - 链路基线：`experiments/results/m9-hb-50ge-link-initial-20261218T042316Z/`、
    `experiments/results/m9-hb-50ge-link-layer34-20261218T042535Z/`
  - 链路/NUMA/iperf3 诊断：`experiments/results/m9-hb-50ge-diag-20261218/`
  - 1 GiB 烟测：`experiments/results/m9-hb-50ge-smoke-20261218T044044Z/`、
    `experiments/results/m9-hb-50ge-smoke-quic-20261218T044235Z/`
  - 10 GiB probe（未绑定/绑定）：`experiments/results/m9-hb-50ge-probe-unpinned-20261218T045252Z/`、
    `experiments/results/m9-hb-50ge-probe-pinned-20261218T045615Z/`
  - 32 GiB 正式矩阵：`experiments/results/m9-hb-50ge-formal-pinned-20261218T055956Z/`
  - netem 可行性 v2：`experiments/results/m9-hb-50ge-netem-v2-20261221/`
  - 接收端可行性诊断与 netem v3：`experiments/results/m9-hb-50ge-rxdiag-20261221/`
- **二进制**：HEAD `5cd8678` 静态 musl（qsync 0.3.0），两端一致，SHA-256
  `a018e9492faf99ded22fb16a3f137d64eddb311959244b468f9b02c73dc87ab0`
- **源文件 / 目标**：32 GiB 非周期 `/dev/urandom` 随机数据；源、目标和
  SHA-256 校验均在两端 `tmpfs`（`/dev/shm`）；1 GiB 只用于烟测，10 GiB
  用于 probe
- **Host / kernel / CPU / NIC**：两端 128 vCPU（4 socket × 32 core，
  8 NUMA，每 NUMA 16 CPU）；kernel 5.15.0-94-generic；2×25G mlx5 slave
  组成 802.3ad LACP bond（`bonding` 报告 `Speed: 50000 Mbps`），MTU 1500；
  TSO/GSO/GRO 开启，`tx-udp-segmentation` 开启，`rx-udp-gro-forwarding`
  关闭；NIC/IRQ 位于同一 NUMA 节点。测试时将发送端和接收端进程绑定到该
  NIC 所在 NUMA 的 16 个 CPU，并临时把 bond `xmit_hash_policy` 从默认
  `layer2` 调为 `layer3+4`；队列结束后自动恢复 `layer2`、`rmem_max/wmem_max`
  （256 MiB → 原值 212992）和 TCP CC（测试期 BBR → 恢复 `cubic`）。
  环境快照见正式结果目录 `env.json` 和各阶段 `env.json`。2026-12-21
  盘点补充：mlx5 ConnectX-4 Lx，每 slave 63 个 combined/RX 队列，ring
  当前 1024、最大 8192，126 个 bond0 队列 IRQ 均在 CPU 32–47 内但分配
  不均；内核支持 UDP GRO socket option。

## 1. 结论摘要

- **正确性与功能全部通过**：
  - 1 GiB 烟测 9/9 通过（6 个 LAN 协议/方向 + 3 个 QUIC N=4/16 烟测），
    10 GiB probe 12/12 通过，全部 `rc=0`、size/SHA-256 通过；
  - 32 GiB 正式矩阵 39/39 通过（另有 13 次丢弃 warm-up 全部 `rc=0`、
    `size_ok=true`），全部正式 run `rc=0`、`size_ok=true`、`sha_ok=true`，
    无超时、无失败；
  - 持久化单 server 共启动/停止 5 组（`node_b` both N=1、`node_a` both N=1、
    `node_b` both N=4/8/16），socket 权限均为 `0600`，组内串行复用正常。
- **50GE LAN TCP 未达到 50G 线速，且存在明显的聚合分流和接收端扩展瓶颈**：
  - LAN 正向 TCP 中位数 **3678.5 MiB/s**（范围 3213.8–3750.1），`auto`
    中位数 3213.7 MiB/s（全部选择 TCP+BBR）；按 50Gbps 理论有效负载
    5960.5 MiB/s 计算，最好单次 3793.4 MiB/s 约占 64%，按实际 wire
    速率约 33.3 Gbps / 50Gbps（66.6%）。
  - LAN 反向 TCP 中位数 **2182.6 MiB/s**（范围 2112.2–2182.6），明显低于
    正向；反向流量在两条 slave 上基本分散（最忙 slave 约 9.4–14.2 Gbps），
    不是 LACP 哈希集中，而是方向性/接收端系统开销差异，原因需进一步隔离。
  - 8 条 TCP 连接在 `layer3+4` 下仍出现哈希偏斜：正向 P8/auto 多数 run
    有一条 slave 承载 51–86% 流量，最忙 slave 达 **20.3–24.2 Gbps**，
    接近单条 25G 上限；这直接压低了正向聚合吞吐，并造成重复间波动。
  - 单连接 TCP `parallel=1` 中位数仅 **974.9 MiB/s**（937.8–1046.1），
    `parallel=8` 为 3243.0 MiB/s，`parallel=32` 反降至 2715.0 MiB/s；
    接收端采样 CPU 随连接数从约 96% 升到约 590%，说明不是简单“加连接即可
    线性放大”，接收端 qsync 处理/竞争成本是第二瓶颈。
- **QUIC 多连接产品路径有效但仍有明显余量**：
  - 正向默认 QUIC N=1 P=8 中位数 494.1 MiB/s（469.8–516.7）；扩展扫描
    N=1 为 505.1，N=4/8/16 分别 **1695.4 / 2098.8 / 1916.1 MiB/s**；
    N=8 相对 N=1 约 **4.2×**，但 N=16 反而下降，接收端采样 CPU 达约
    757% 并出现大量 UDP 接收缓冲错误（N=16 约 77k–88k，N=8 约 1.3k–3.1k）。
  - 反向默认 QUIC N=1 中位数 420.7 MiB/s（420.5–429.3）；未做反向多连接
    扫描。
- **50GE 链路基线容量存在，但 qsync 尚未用满**：绑定后 4 个独立 pinned
  iperf3 进程合计 5616.7 MiB/s（约 47.1 Gbps，约 50GE 线速 94%），说明
  硬件/LACP 聚合能力足够；qsync 正向最好 3793.4 MiB/s 只达到其约 67%。
- **netem 可行性 v2（2026-12-21）修正了初测结论**：
  - 4 个 iperf3 UDP 进程或 16/32 进程在 1400B 包下均无法达到 50G
    （iperf3 3.9 无 UDP GSO、用户态 pacing/包率限制；netem 下约 6–9 Gbps）。
  - 使用自写 UDP GSO 发送器（16 进程、64.4KB GSO 包拆 46×1400B）后，
    `netem delay 100ms loss 0.01% limit 1000000 rate 50gbit` 在 qdisc 层
    可承载约 50Gbps：发送 51.6Gbps，qdisc 转发 53.15GB（约 50Gbps
    rate 整形）、仅 87 个 qdisc 丢弃；接收端收到约 47.8Gbps，但端到端
    仍有 7.3% 丢包。
  - v2 的接收端丢包结论已被同日的接收端诊断（下述 v3）修正：当时未启用
    UDP GRO、未做流到 LACP slave 的均衡；无 GRO 且未均衡流时接收端在
    约 42–44Gbps 饱和，不能把 7.3%–24.9% 丢包全部归因于 NIC/RSS/ring。
  - 低速率（4×2Gbps）验证和 2026-12-21 v3 均确认：netem 随机丢包以
    GSO 聚合包（约 64KB、46 个 1400B 分段）为单位，突发粒度明显大于
    逐 MTU 包独立丢包。
- **接收端可行性诊断与 netem v3（2026-12-21）**：
  - 未启用 GRO 的均衡流测试：P32 发送 47.00Gbps、接收 41.95Gbps
    （丢 10.74%），P64 接收 43.58Gbps（丢 7.27%）；损失可由 B 端
    `UdpRcvbufErrors` 与 slave `rx_drop` 完整解释，接收端在约
    42–44Gbps 饱和。
  - 通过短时探测为每个目标端口绑定源端口，把流精确 50/50 分配到两条
    bond slave（P32 发送端两 slave 均 24.205GB）；启用 UDP GRO 后，
    P32 两次重复均为发送 47.001Gbps、接收 47.001Gbps、**0 丢包**、
    0 UDP 错误、0 `rx_drop`（首次运行丢 0.0017%）；B 忙核约 4/16。
    P64 GRO 为 46.97–46.99Gbps（丢 0.03–0.07%）；ring 8192 无收益。
    该基线达到约 48.4Gbps wire（约 97% 50GE），接收端可行性通过。
  - netem v3（P32 + 均衡流 + GRO，约 47Gbps 报价）：loss 0.01% only
    丢 0.0263%（qdisc drop 84，max gap 46）；delay 100ms only 丢
    0.0641%；loss + rate 50gbit（无 delay）丢 0.0324%；delay + loss +
    rate 50gbit 丢 **0.1986%**（qdisc drop 78、max gap 92），其中大部分
    额外丢包发生在 netem Sent 与发送端 bond tx 之间（约 56,600 个分段，
    slave qdisc drop 仅 2462）；B 端 UDP 错误 0、`rx_drop` 0。报价
    51.86Gbps 时丢 2.2448%（qdisc drop 79；netem Sent 37.039M pkt vs
    A bond tx 36.215M pkt），接收端本身仍无错误。说明在 50Gbit
    rate/delay 整形下，发送侧/bond/NIC 路径出现 qdisc 之外的突发丢包。
  - 因此 50GE WAN 正式矩阵仍暂不启动：接收端无 netem 基线已通过，但
    netem 50Gbit 的端到端发送侧额外丢包、以及 GSO 46 分段突发丢包粒度
    仍不满足正式 WAN 矩阵的干净基线要求；本报告不给出 50GE WAN qsync
    结论。
- **未修改产品代码、默认值或 `auto` 策略**；`auto` 在两端支持 BBR 时均
  选择 TCP+BBR（`auto_bbr=true`）。

## 2. 方法

### 2.1 50GE 环境与链路基线

- 链路为两端各 2×25G mlx5 slave 的 802.3ad LACP bond，MTU 1500；先确认
  bond 报告 50000 Mbps、两条 slave 均为 up、offload 配置一致。
- 默认 `layer2` 哈希下表外对同主机对的流集中在一条 slave；测试期间改为
  `layer3+4`，记录每 slave `/proc/net/dev` 收发包/字节/错误/丢弃差值，
  结束后恢复 `layer2`。管理网与数据网不在仓库记录细节。
- 链路基线使用 iperf3 8 秒测量（前 2 秒丢弃）；由于未绑定的 iperf3 进程
  会落到非 NIC NUMA 节点，runner 早期的未绑定 `link-baseline.csv` 仅保留
  作原始记录，容量判断使用诊断目录中的 pinned 结果。诊断包括单流、
  P=8/32 单进程、2/4 个独立进程和每进程 pinned 到 NIC NUMA CPU 的测试。
- 软件 netem 可行性：初测使用发送端 4 个 UDP iperf3 进程（不同端口）测
  无 netem 与 `netem delay 100ms loss 0.01% limit 100000 rate 50gbit`，
  测试后清理 qdisc。2026-12-21 复测（v2）改用更多 iperf3 进程、大
  socket buffer/`limit 1000000` 以及自写 UDP GSO 生成器（1400B×46
  分段）和批量接收器，对比 qdisc 层与端到端结果；仅作为 50GE WAN
  是否具备执行条件的检查，未启动 qsync WAN 矩阵。
- 接收端可行性诊断（2026-12-21，v3）：只读盘点两端 NIC/IRQ/qdisc/
  sysctl/ring；使用 `gsosend`/`gsosend2` + `gsorecv3`（`recvmmsg` +
  UDP_GRO）和 `snapshot.py` 采集每端口、每 CPU、IRQ、qdisc、netdev 与
  UDP 计数。发送前通过 1ms 小流量探测每个 `(src_port, dst_port)` 流
  所属发送端 bond slave，按 50/50 选择源端口；对比无 GRO/GRO、
  ring 8192、接收进程绑定方式，以及 netem 条件隔离（loss、delay、
  rate 及其组合）。每次发送 8s，接收 10–15s，所有临时设置测试后恢复。
  诊断工具、脚本和所有阶段结果在本轮未入库 raw 目录的 `summary.md`
  与 `results_stage*.json` 中。

### 2.2 常驻 server 与 qsync 执行

- `server_mode=persistent`，所有传输使用常驻单 server：
  `server --start --control-socket <sock> --transport both --port-range
  <port-range> --quic-connections <N> --quic-udp-buffer 64MiB
  --checkpoint-bytes 16MiB --checkpoint-interval 100ms --idle-timeout 60s`，
  控制 socket 权限 `0600`；`send` 只通过 `--server-socket` 附加，不传
  `--port-range`/`--quic-connections` 等 server 侧参数。每组按接收端、
  transport 和 `quic_connections` 分组，组内 warm-up 与正式测量串行复用
  同一 server，组结束 `--stop` 并确认 socket 删除。
- QUIC N=4/8/16 在启动时由 `--quic-connections` 固定，因此分别启动常驻
  server（独立 control socket 和 port range，端口范围宽 N），不是单 server
  动态调整连接数。`server --transport both` 在 N=1 组中同时覆盖 `tcp`、
  `quic` 和 `auto` 探测路径。
- 正式矩阵：`HB50-LAN-FWD/REV`（32 GiB，tcp/quic/auto，`parallel=8`，
  repeat=3，warmup=1）；`HB50-SCAN-TCP-FWD-P1/P8/P32`（32 GiB，repeat=3，
  warmup=1）；`HB50-SCAN-QUIC-FWD-N1/N4/N8/N16`（32 GiB，`parallel=32`，
  repeat=3，warmup=1）。总计 13 次 warm-up + 39 次正式测量，正式队列从
  04:57:22Z 运行至 05:59:56Z（约 62 分钟，含每次源/目标 SHA-256 校验）。
- 源文件在两端并行生成：`/dev/urandom` 32 GiB 写入 `/dev/shm`；每次正式
  run 校验接收端文件大小和 SHA-256（`openssl dgst -sha256`，在没有
  openssl 时回退 `sha256sum`）。每个 run 采样发送端/接收端 qsync 进程
  CPU、线程数、峰值 RSS、`/proc/net/snmp` UDP 计数、bond/ slave
  `/proc/net/dev` 计数和 PCI IRQ 事件计数；每 run 后删除目标文件。
- 所有 qsync 进程使用 `taskset` 绑定到 NIC 所在 NUMA 的 16 个 CPU；发送
  端显式 TCP 设置 BBR，`auto` 由产品策略选择；测试结束后恢复 sysctl 和
  TCP CC。

## 3. 链路基线、NUMA 与 netem 可行性

### 3.1 链路/NUMA 诊断

| 测试（pinned 到 NIC NUMA，除注明外） | 结果（MiB/s） |
|---|---:|
| iperf3 正向单流，接收端 pinned | 2715.3 |
| iperf3 正向单流，两端 pinned | 2751.9 |
| iperf3 正向单流，仅发送端 pinned | 1297.6 |
| iperf3 正向 P=8 单进程 | 2348.2 |
| iperf3 正向 P=32 单进程 | 2686.6 |
| iperf3 反向 P=8 单进程 | 2555.5 |
| iperf3 反向 P=32 单进程 | 2560.8 |
| 2 个独立 iperf3 进程（各 P=1，正向，两端 pinned） | 2806.8（1403.9 + 1402.9） |
| 4 个独立 iperf3 进程（各 P=1，正向，两端 pinned） | **5616.7**（各约 1403–1405） |

- 未绑定接收端进程落在非 NIC NUMA 时，正向单流约 1.2–1.3 GiB/s；将
  接收端或两端绑定到 NIC NUMA 后提升到约 2.7 GiB/s；4 个独立进程合计
  5616.7 MiB/s（约 47.1 Gbps），证明 LACP 聚合链路容量可达约 50GE 线速。
- 单进程 iperf3 约 2.35–2.75 GiB/s 受进程/CPU 能力限制，不能把单进程
  数值当作 50GE 链路极限。
- 默认 `layer2` 下同主机对流集中到单一 slave；`layer3+4` 后多流可分散，
  但每条流仍静态绑定哈希结果，流数不足或源端口组合不巧时仍会偏斜。

### 3.2 50GE WAN netem 可行性 v2

#### 初测（2026-12-18，iperf3 1400B，默认小 buffer、limit 100000）

| 发送端测试 | 合计 MiB/s | 说明 |
|---|---:|---|
| 4 个 UDP iperf3 进程，无 netem | 1291.6 | 软件生成/接收本身未达 50G |
| 4 个 UDP iperf3 进程，加 netem | 392.2 | `delay 100ms loss 0.01% limit 100000 rate 50gbit`；qdisc 有 179 包丢弃 |

#### 复测 v2（2026-12-21，`m9-hb-50ge-netem-v2-20261221/`）

- **iperf3 多进程/大 buffer**：16/32 进程、1400B 包、`rmem/wmem_max=256MiB`、
  `rmem/wmem_default=128MiB`、`netem ... limit 1000000` 时，无 netem
  发送 38.2/46.2Gbps、接收估算 27.2/33.5Gbps（丢包 28.8/27.4%）；
  加 netem 后仅约 6–9Gbps。iperf3 3.9 无 UDP GSO，1400B 包率、用户态
  pacing 和接收端能力不足，不能作为 50G 生成器。
- **自写 UDP GSO 生成器/接收器**（16 进程，每 64.4KB GSO 包拆 46 个
  1400B 分段，报价约 52Gbps；接收端为 `recvmmsg` 批量接收）：

| 条件（P16，cpus 32–47） | 发送 Gbps | netem qdisc | 接收端 | 备注 |
|---|---:|---|---:|---|
| 无 netem 基线 | 47.31 | noqueue | 35.51 Gbps（丢 24.94%） | 接收端成为瓶颈 |
| loss 0.01% only | 47.35 | Sent 48.77GB/33.82M pkt，drop 91 | 37.48 Gbps（丢 20.72%） | 丢包在接收端 |
| loss 0.01% + rate 50gbit（无 delay） | 51.99 | Sent 53.55GB/37.13M pkt，drop 74 | 41.35 Gbps（丢 20.35%） | 接收端瓶颈 |
| delay 100ms + loss 0.01% + rate 50gbit | 51.60 | Sent 53.15GB/36.86M pkt，drop 87 | **47.79 Gbps（丢 7.30%）** | qdisc 承载约 50G |

- 接收端丢包现象（v2 当时观察）：无 netem 基线已出现大量丢包；v2
  测试期间接收端 `UdpRcvbufErrors` 从 24.78M 增至 38.44M（净增约
  13.7M），两 slave `rx_drop` 增加约 8.8M/12.7M，而接收端进程忙核
  仅约 7–9/16；当时归因于 NIC/RSS/ring/socket 接收路径，而不是 qdisc
  层丢弃。v3 进一步表明其中大部分可通过 UDP GRO、流均衡和源端口
  映射消除（见 3.3），因此不能把 v2 的数字当作接收硬件上限。
- **低速率丢包语义验证**（4 个 2Gbps 发送器，netem delay 100ms +
  loss 0.01% + rate 50gbit，tuned buffers）：发送 3,571,440 个分段，
  接收 3,570,934 个，丢失 506 个 = **11 个 GSO 大包 × 46 分段**；
  qdisc `dropped` 计数正好 11。等效字节丢包率约 0.014%（目标 0.01%，
  样本仅 11 个 GSO 事件），但丢包事件以约 64KB 聚合包为单位，突发
  粒度明显大于逐 MTU 包独立丢包。

v2 结论：**netem qdisc 本身可以在 GSO 流量下承载约 50Gbps 的 rate/delay
整形**；当时观察到的 7.3%–24.9% 接收端丢包在 v3 中被证明与未启用
UDP GRO、未做 LACP 流均衡和接收端约 42–44Gbps 饱和有关，不能只归因于
NIC/RSS/ring。GSO 丢包粒度结论保留，见 3.3。

### 3.3 50G 接收端可行性诊断与 netem v3（2026-12-21）

- **盘点**：两端 bond0 为 2×25G mlx5（ConnectX-4 Lx），每 slave 63 个
  combined/RX 队列，RSS 间接表覆盖 63 队列；ring 当前 1024、最大 8192；
  126 个 bond0 队列 IRQ 全部分配在 CPU 32–47，但分配不均（部分 CPU
  4–9 个 IRQ、最忙 CPU 18 个）；默认 `xmit_hash_policy=layer2`、
  `rmem/wmem_max=212992`、`netdev_max_backlog=1000`、`cubic`、
  `qdisc noqueue`。GRO 开启、`rx-udp-gro-forwarding` 关闭；UDP_GRO
  socket option 可用。发送端 slave `mq + fq_codel` 的 qdisc 丢弃在
  `/proc/net/dev` 的 `tx_drop` 中可能为 0，需用 `tc -s qdisc` 和
  发送/接收包数核对。
- **LACP 流均衡**：未均衡时 16/32/64 条流在两条 25G slave 上明显偏斜
  （如 P32 GRO 约 67/33，单 slave 过载，5.59M 包在到达接收端前丢失）。
  通过短时探测为每个目标端口绑定源端口、按 50/50 分配后，P32 发送端
  两 slave 均为 24.205GB（约 48.4Gbps wire），A 端 qdisc 丢弃为 0。
- **无 netem 接收端结果**（47Gbps 报价，P32/P64）：

| 试例 | 发送 Gbps | 接收 Gbps | 丢包率 | B UDP 错误 / `rx_drop` | B 忙核 |
|---|---:|---:|---:|---|---:|
| P16 no-GRO（未均衡） | 47.14 | 42.49 | 9.85% | 2.12M / 0.97M | 7.06 |
| P32 no-GRO（均衡） | 47.00 | 41.95 | 10.74% | 1.82M / 1.79M | 7.14 |
| P64 no-GRO（均衡） | 47.00 | 43.58 | 7.27% | 2.42M / 18.8k | 8.81 |
| P32 GRO（均衡） | 47.00 | **47.00** | **0.0017%** | 0 / 0 | 4.23 |
| P32 GRO 重复 r1/r2 | 47.001 | **47.001** | **0%** | 0 / 0 | 4.0–4.2 |
| P64 GRO（均衡） | 47.00 | 46.97 | 0.0728% | 0 / 0 | 5.36 |
| P64 GRO pool（均衡） | 47.00 | 46.99 | 0.0314% | 0 / 175 | 3.91 |
| P32 GRO + ring 8192 | 47.00 | 46.78 | 0.4656% | 0 / 0 | 5.81 |

  说明：P16 GRO 在 48.77Gbps 报价（约 50.2Gbps wire，超过 2×25G 容量）
  时丢 1.19%，A 端 qdisc 丢弃 18k 且发送包数不足，属发送/链路侧丢包，
  B 端 UDP 错误和 `rx_drop` 均为 0。无 GRO 时丢失基本由 B 端
  `UdpRcvbufErrors` 与 slave `rx_drop` 解释；GRO 接收器 `recv_gro_msgs`
  约为 1.3–1.4M（总 `recv_msgs` 约 1.39M），`recvmmsg` 调用约 90k
  （无 GRO 约 468k），接收进程 CPU 约 31–34s/32 进程。ring 8192 没有
  收益，未作为必要配置。
- **netem v3 隔离结果**（P32 均衡流 + GRO，除注明外报价约 47Gbps，
  接收 14–15s 以覆盖 delay/rate 队列排空）：

| netem 条件 | 发送 Gbps | 接收 Gbps* | 丢包率 | max gap | qdisc dropped | B UDP 错误 / `rx_drop` |
|---|---:|---:|---:|---:|---:|---|
| loss 0.01% only | 47.00 | 46.99 | 0.0263% | 46 | 84 | 0 / 0 |
| delay 100ms only | 46.84 | 46.81 | 0.0641% | 571 | 0 | 0 / 1127 |
| loss 0.01% + rate 50gbit | 47.00 | 46.98 | 0.0324% | 46 | 78 | 0 / 0 |
| delay 100ms + loss 0.01% | 47.00 | 46.91 | 0.1899% | 46 | 70 | 0 / 0 |
| delay 100ms + loss 0.01% + rate 50gbit | 46.76 | 46.67 | 0.1986% | 92 | 78 | 0 / 0 |
| 同上，报价 51.86Gbps | 51.86 | 50.70* | 2.2448% | 6624 | 79 | 0 / 0 |

  \* 接收 Gbps 沿用 8s 名义窗口，rate/delay 排空时实际交付窗口更长；
  52Gbps 试例实际接收 36,211,300 个分段（50.696GB payload）。所有试例
  `UdpRcvbufErrors=0`；B 端接收包数基本等于 A 端实际发出包数。额外损失
  主要发生在 netem qdisc 之后、A 端 bond `tx_packets` 之前（例如
  delay+loss+rate 试例 netem Sent 33.398M pkt vs A bond tx 33.342M pkt，
  slave qdisc drop 仅 2,462；51.86Gbps 试例 37.039M vs 36.215M），即
  发送侧/bond/NIC 路径的突发丢包，而非接收端。
- **GSO 丢包粒度**：loss-only/rate/delay-loss 试例的接收端 max gap 为
  46（偶尔 92），qdisc 丢包计数约 70–84 个 GSO 包；与低速率验证的
  506 分段 = 11×46 一致。netem 0.01% 对应约 0.01% 的字节/分段比例，
  但每次丢包约 64KB 突发，而非逐 MTU 独立丢包。
- **结论**：测试机接收端在“均衡流 + UDP GRO + 47Gbps payload（约
  48.4Gbps wire）”下达到约 97% 50GE 且无丢包，接收可行性通过；但
  netem 在 50Gbit delay/rate 整形下存在 qdisc 之外的发送侧/链路突发
  丢包（0.03–0.2% @47Gbps，2.2% @52Gbps 报价）和 GSO 46 分段丢包
  粒度，仍不足以作为 50GE WAN 正式 qsync 矩阵的干净损伤基线。下一步
  需定位/消除发送侧突发丢包并确认 GSO 丢包语义，或改用硬件损伤仪/
  更高性能仿真；本轮不启动 50GE WAN 正式矩阵。

## 4. 小规模与 probe 结果

### 4.1 1 GiB 烟测

| Case | tcp | quic | auto |
|---|---:|---:|---:|
| HB50-SMOKE-LAN-FWD | 1788.4 | 396.5 | 2036.4 |
| HB50-SMOKE-LAN-REV | 1170.8 | 341.9 | 1522.9 |

QUIC 多连接烟测：正向 N=4 为 856.2、N=16 为 837.0，反向 N=4 为 599.3
MiB/s；9/9 全部 `rc=0`、size/SHA 通过。1 GiB 启动/哈希占比高，只用于
功能烟测，不作为性能结论。

### 4.2 10 GiB probe（未绑定 vs pinned）

| Case | 协议 | 未绑定 MiB/s | pinned MiB/s |
|---|---|---:|---:|
| HB50-PROBE-LAN-FWD | tcp | 1764.6 | 3094.4 |
| HB50-PROBE-LAN-FWD | quic | 382.4 | 555.3 |
| HB50-PROBE-LAN-FWD | auto | 2040.8 | 3182.6 |
| HB50-PROBE-LAN-REV | tcp | 1488.4 | 2135.0 |
| HB50-PROBE-LAN-REV | quic | 460.6 | 424.9 |
| HB50-PROBE-LAN-REV | auto | 1361.1 | 2086.6 |

12/12 probe 全部 `rc=0`、size/SHA 通过。pinned 除反向 QUIC 单次略降
（460.6 → 424.9，约 -7.7%）外均有明显提升；这也验证了正式矩阵固定
CPU affinity 的必要性。

## 5. 32 GiB 正式矩阵结果

### 5.1 正确性与持久化生命周期

- 39/39 正式测量 `rc=0`、`size_ok=true`、`sha_ok=true`；13/13 warm-up
  `rc=0`、`size_ok=true`。
- 5 组常驻 server 按组启动并停止，socket 权限均为 `0600`；队列结束记录
  `PERSISTENT server stopped`，两端 `xmit_hash_policy=layer2 0`、
  `rmem_max=212992`、`tcp_congestion_control=cubic` 已恢复。
- 所有 `auto`（6/6，正反各 3 次）选择 `Tcp`，`auto_bbr=true`，与两端
  支持 BBR 的策略一致；没有进入 QUIC 探测。

### 5.2 默认 LAN 矩阵（中位数 MiB/s，3 次测量）

| Case | 协议 | 选中 transport | 中位数 | min–max |
|---|---|---|---:|---:|
| HB50-LAN-FWD | tcp | Tcp | 3678.5 | 3213.8–3750.1 |
| HB50-LAN-FWD | quic | Quic | 494.1 | 469.8–516.7 |
| HB50-LAN-FWD | auto | Tcp | 3213.7 | 3115.9–3793.4 |
| HB50-LAN-REV | tcp | Tcp | 2182.6 | 2112.2–2182.6 |
| HB50-LAN-REV | quic | Quic | 420.7 | 420.5–429.3 |
| HB50-LAN-REV | auto | Tcp | 2179.2 | 2167.1–2206.5 |

`auto` 的默认参数与 tcp 相同（`parallel=8`、TCP chunk 16 MiB、
inflight 2）；其吞吐与显式 tcp 的差异来自哈希分布/运行波动，不是 `auto`
额外协议开销。

### 5.3 TCP 与 QUIC 扩展扫描（32 GiB，中位数 MiB/s）

| Case | 协议/参数 | 中位数 | min–max | 选中 |
|---|---|---:|---:|---|
| HB50-SCAN-TCP-FWD-P1 | tcp P=1 | 974.9 | 937.8–1046.1 | Tcp |
| HB50-SCAN-TCP-FWD-P8 | tcp P=8 | 3243.0 | 3210.3–3703.1 | Tcp |
| HB50-SCAN-TCP-FWD-P32 | tcp P=32 | 2715.0 | 2702.6–2870.4 | Tcp |
| HB50-SCAN-QUIC-FWD-N1 | quic N=1 P=32 | 505.1 | 501.9–519.0 | Quic |
| HB50-SCAN-QUIC-FWD-N4 | quic N=4 P=32 | 1695.4 | 1690.8–1697.0 | Quic |
| HB50-SCAN-QUIC-FWD-N8 | quic N=8 P=32 | 2098.8 | 2084.7–2116.8 | Quic |
| HB50-SCAN-QUIC-FWD-N16 | quic N=16 P=32 | 1916.1 | 1897.9–1962.2 | Quic |

## 6. 观测与解释

### 6.1 LACP 分流与 50G 利用率

- 以每次 run 的发送端 bond slave `tx_bytes` 差值和 qsync 传输 elapsed
  计算，TCP 正向 P8/auto 的分流明显不均：

| Case（run） | 两 slave 流量占比 | 最忙 slave 线速 |
|---|---:|---:|
| LAN-FWD tcp r1 / r2 / r3 | 38/62、14/86、65/35 | 20.3 / 24.2 / 21.0 Gbps |
| LAN-FWD auto r1 / r2 / r3 | 38/62、37/63、49/51 | 16.9 / 21.0 / 14.5 Gbps |
| SCAN-TCP-P8 r1 / r2 / r3 | 85/15、62/38、76/24 | 23.9 / 20.1 / 21.6 Gbps |
| SCAN-TCP-P32 r1 / r2 / r3 | 47/53、34/66、59/41 | 13.3 / 15.6 / 14.1 Gbps |
| LAN-REV tcp r1 / r2 / r3 | 26/74、49/51、63/37 | 14.2 / 9.4 / 12.0 Gbps |

- 正向 P8 最忙 slave 达 20.3–24.2 Gbps（单口 25G 的 81–97%），另一 slave
  经常闲置，因此正向 3678.5 MiB/s 并不是 50G 总带宽上限，而是最忙
  25G 成员口先饱和。P32 分流更均衡（最忙 13.3–15.6 Gbps），但吞吐反而
  下降，说明哈希均衡之外还有 qsync 处理成本。
- 50Gbps 对应 5960.5 MiB/s 理论有效负载；考虑 1500 MTU 和 TCP/IP 头，
  实测每 32 GiB wire 流量约 35.93 GB（payload 约 34.36 GB，开销约
  4.6%），线速有效吞吐上限约 5.7 GiB/s。正向 TCP 中位数 32.3 Gbps wire
  （64.5% 50G），最好 3793.4 MiB/s 约 33.3 Gbps（66.6%）。
- 反向 TCP 分流较均衡且最忙 slave 只有 9.4–14.2 Gbps，排除“反向 LACP
  偏斜”作为主因。反向接收端系统 CPU（约 101–106 s/次 32 GiB）明显高于
  正向接收端（约 57–65 s/次），同时反向 sender 采样 CPU 更低（约 101–107%
  vs 正向 184–215%）；两端主机在测试时的 NUMA/内存状态和方向路径不对称
  可能参与其中，本轮未做隔离，列为后续复测项。

### 6.2 单连接与接收端扩展

- TCP P1 中位数 974.9 MiB/s（wire 约 8.6 Gbps），远低于同链路 pinned
  iperf3 单流约 2.7 GiB/s；接收端采样 CPU 约 96%（采样窗口含命令启动/
  结束开销，活跃期约为 1 个 CPU 核以上），说明单连接主要受 qsync
  接收端单连接流水线限制，而不是 25G 链路。
- P1 → P8 → P32：sender 采样 CPU 约 65% → 187% → 191%，receiver 采样
  CPU 约 96% → 406% → 590%，线程数 7 → 14 → 38；P32 吞吐为 2715.0，
  低于 P8 的 3243.0。连接数增加没有带来线性扩展，且接收端 CPU/竞争成本
  上升；这与“每连接一个阻塞线程 + 共享接收状态/分配器”的结构相符，
  需要进一步 profiling 才能定位具体热路径。
- 采样指标的口径：`mib_s` 来自 qsync 自报传输阶段 elapsed；CPU/RSS/
  线程数采样覆盖整个 qsync CLI 进程窗口（含传输前后阶段），因此表中
  `recv_cpu_pct`/`sender_cpu_pct` 是窗口平均值，活跃传输期通常更高；
  接收端为持久化 server，`recv_peak_rss_kib` 是进程生命周期高水位，
  不是单次会话峰值。吞吐比较统一使用 `mib_s`。
- 资源量级：TCP P1/P8/P32 发送端 RSS 约 3.3/10.5/35 MiB，接收端常驻
  server 生命周期高水位约 102 MiB（正向）、75–77 MiB（反向）；线程数
  4/11/35（发送）和 7/14/38（接收）。QUIC N=1 P=8 发送端约 57 MiB，
  N=1 P=32 约 112 MiB；N=4/8/16 发送端约 198–280 MiB、接收端约
  221–373 MiB，线程数 39–53（N=16 最多 51/53）。

### 6.3 QUIC 多连接结果

- 正向 P=32 下 N=1 为 505.1 MiB/s，N=4/8/16 为 1695.4/2098.8/1916.1；
  N=8 相对 N=1 约 4.2×。per-connection 吞吐随 N 增大下降明显，说明增加
  endpoint/runtime 带来 CPU/调度/包处理成本；N=16 相比 N=8 反而下降 8.7%。
- 分流：QUIC N=1 几乎全部集中在单一 slave；N=4 多数 run 为 50/50
  （一次 76/24）；N=8 有一次 75/25、其余约 50/50；N=16 为 38–62% 分布，
  但没有转化为更高吞吐。
- UDP 接收缓冲错误随 N 上升：
  - N=1：个别 run 5–24 个 `UdpRcvbufErrors`，可忽略量级；
  - N=4：1/3 run 26 个；
  - N=8：3/3 run 1328–3117 个，部分 run 伴生 1114–3210 个 bond rx_drop；
  - N=16：3/3 run 77,596–87,610 个，伴生 3,920–9,081 个 bond rx_drop。
  默认 `--quic-udp-buffer` 64 MiB 总预算在 N=16 时每连接约 4 MiB，叠加
  50GE 突发更容易触发接收缓冲不足；同时 N=16 接收端采样 CPU 中位数约
  757%、发送端约 502%，说明 N=8 以上同时受到 CPU 和 UDP 缓冲约束。
- 显式 TCP 行中无发送端 TX drop；仅 `HB50-LAN-FWD auto r1` 出现一次
  bond rx_drop 481（约 33M 包中的 0.0015%），其余 TCP 行 per-slave
  err/drop 为 0，未形成吞吐解释因素。`ethtool -S` 在本次环境中未返回
  可用计数器字段（结果 CSV 中 NIC 字段为空），网络层以 `/proc/net/dev`
  和 `/proc/net/snmp` 为准。

## 7. 决策与后续

- **不修改产品代码、默认值或 `auto` 策略**：本阶段所有功能、正确性、
  持久化单 server 多会话/多连接和边界条件通过；性能差距有明确环境与
  接收端原因，尚不足以凭感觉改默认值。
- **50GE LAN 后续优先项**：
  1. 对 TCP 接收端做 profiling，拆解 BLAKE3、socket 读取/拷贝、tmpfs
     写入、meta/checkpoint/ACK、锁和调度占比，解释 P1 约 1 GiB/s 和
     P32 CPU 升高/吞吐回退；
  2. 在不改网络的前提下做多应用/多常驻 server 并发实验（每个应用独立
     control socket/port range，例如 4×8 连接），对照单进程 P8/P32 的
     总吞吐、每 slave 分布和 CPU；当前单常驻 server 只支持串行会话，
     不能直接并发复用同一个 socket；
  3. 由管理员核对交换机 LAG 哈希配置并观察成员口计数；主机
     `xmit_hash_policy` 当前已是 `layer3+4`，标准选项里哈希熵最多；
  4. 复测反向 TCP 方向性差异（控制两端 NUMA/内存状态和目的文件分配
     位置，必要时做同机/清洁环境跨方向 A/B）；
  5. QUIC 多连接继续以 N=8 为候选工作点，针对 N=16 检查 UDP 缓冲预算和
     接收端 CPU/锁竞争，后续再评估是否需要在产品上调参。
- **50GE WAN 暂不启动**：2026-12-21 接收端诊断在源端口均衡流 +
  UDP GRO 下达到 47.0Gbps（约 48.4Gbps wire、约 97% 50GE）、0–0.002%
  丢包，接收端可行性已通过；但该基线使用的是诊断工具（UDP_GRO +
  源端口均衡），qsync 产品路径的 50G 接收仍需单独验证。netem 在
  50Gbit delay/rate 整形下仍有 qdisc 之外约 0.03–0.2%（47Gbps 报价）
  和约 2.2%（52Gbps 报价）的发送侧/链路突发丢包，且 GSO 丢包粒度为
  46 个分段（约 64KB），因此仍不启动 50GE WAN 正式矩阵。下一步需
  定位/消除发送侧突发丢包（netem 输出突发 vs bond/NIC TX ring/交换机
  缓冲）并确认 GSO 丢包语义是否可接受；否则考虑硬件损伤仪或更高性能
  仿真。本报告不给出 50GE WAN qsync 结论。
- **200GE 未启动**；10GE 扩展扫描（QUIC N=4/8、TCP parallel=8/32）仍待
  补做。
- 相关入口：`experiments/configs/m9-hb-50ge.json`、
  `experiments/scripts/run_m9_hb.py`、计划
  [m9-high-bandwidth-plan.md](m9-high-bandwidth-plan.md)；10GE 基线见
  [m9-hb-10ge.md](m9-hb-10ge.md)、常驻对照见
  [m9-hb-10ge-persistent.md](m9-hb-10ge-persistent.md)。

## 8. Raw-data integrity

- 烟测：`results.csv`、`results.jsonl`、`env.json`、逐 run 日志和 metrics
  存在；9/9 `rc=0`、size/SHA 通过。
- probe：未绑定 6/6、pinned 6/6 `rc=0`、size/SHA 通过；原始结果分别在
  `m9-hb-50ge-probe-unpinned-20261218T045252Z/` 和
  `m9-hb-50ge-probe-pinned-20261218T045615Z/`。
- 正式矩阵：`results.csv`、`results.jsonl`、`env.json`、`queue-run.log`、
  `queue-config.json`、逐 run 日志和 metrics 存在；39/39 正式 run
  `rc=0`、`size_ok=true`、`sha_ok=true`；5 组常驻 server 均记录
  start/stop 且 socket 清理完成。
- netem 可行性 v2：`experiments/results/m9-hb-50ge-netem-v2-20261221/`
  包含 `results.json`/`run.log`（iperf3 v2）、`gso_results.json`/`gso.log`
  （首轮 GSO，接收端 glob 采集只保留部分端口）、`gso2_results.json`/
  `gso2.log`（recvmmsg 接收端，全部端口）、`summary.md`、脚本和 C 源码；
  `gso2` 中标签为 lowrate 的两条 trial 实际仍是 52Gbps 报价（配置错误，
  不作为低速率证据）；低速率验证为单独的 4×2Gbps 手工测试，记录见
  `summary.md`。
- 接收端诊断与 netem v3：`experiments/results/m9-hb-50ge-rxdiag-20261221/`
  包含 `inventory-A/B.txt`、`irq-bond0-A/B.txt`、`gsosend.c`/`gsosend2.c`、
  `gsorecv3.c`、`snapshot.py`、`run_rxdiag.py`、`summary.md`、
  `results_stage1.json`（首轮未均衡流 P16/P32/P64 与 ring 8192 对比）、
  `results_stage1b.json`（未均衡流 GRO/pool 对比）、`results_stage1c.json`
  （均衡流/GRO/no-GRO/ring/pool 对比）、`results_stage2.json`（r1/r2
  重复与 netem 参数错误）、`results_stage2b.json`（52G netem 接收窗口
  10s 导致 `NoPorts` 尾丢，已作废）、`results_stage2c.json`（最终 netem
  三条件，接收 14–15s）、`results_stage2d.json`（delay/rate/delay+loss
  隔离）以及对应 `run_stage*.log`。所有结果在 raw 目录的 `summary.md`
  中汇总。
- 测试后检查：两端 bond `xmit_hash_policy` 恢复 `layer2`，`rmem_max`
  恢复 `212992`，`net.core.netdev_max_backlog` 恢复 `1000`，TCP CC 恢复
  `cubic`，B 端 slave ring 恢复 1024/1024，bond0 qdisc 为 `noqueue`
  且无残留 filter；测试目录 `/dev/shm/m9-hb-50ge` 和临时 metrics
  文件已清理（原有 `/dev/shm/testfile` 等文件保留），无残留
  qsync/iperf3/gsosend/gsorecv3 测试进程；irqbalance 保持运行；远端
  `/root/m9/rxdiag/` 工具和结果保留。
