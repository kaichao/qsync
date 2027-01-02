# M9 高带宽 50GE 基线报告（常驻单 server 多连接路径）

日期：2026-12-18（UTC）；接收端可行性诊断、netem v3 与发送侧突发丢包定位补充 2026-12-21（UTC）；50GE LAN 性能 profiling、写路径/checkpoint 与流均衡优化补充 2026-12-22（UTC）；独立 NVMe 路径最小验证补充 2026-12-22（UTC）；C1 单写者/写合并原型 50GE tmpfs A/B 补充 2026-12-23（UTC）；C2 同 inode 对齐 O_DIRECT 原型 NVMe XFS/ext4 A/B 与 50GE tmpfs 回退回归补充 2026-12-23（UTC）；50GE WAN 仿真基线（leaf/PHY 诊断与 6 条件）补充 2026-12-24（UTC）；50GE WAN qsync 产品路径烟测补充 2026-12-24（UTC）；50GE WAN 正式矩阵部分结果、单轮优化探索、TCP socket buffer 选项实现与产品路径小覆盖补充 2026-12-24（UTC）；50GE WAN QUIC 32 GiB 稳态探索（round 5）与 inflight=2 探索（round 6）补充 2026-12-24（UTC）；16 小时后台矩阵（A1/A2/B1/B2/C/D，含完整 WAN 默认/调优矩阵与 LAN 全量回归）补充 2026-12-24（UTC）；最小验证（P1/P1B LAN 回归 A/B 与 P2 QUIC 流控窗口原型）补充 2026-12-25（UTC）；C2 同 inode 对齐 `O_DIRECT` 写路径产品化（`--write-mode`）验证补充 2026-12-25（UTC）；50GE 最小回归与 commit 流水线 NVMe A/B 验证补充 2026-12-25（UTC）
状态：50GE LAN 基线阶段完成；2026-12-24 16 小时后台矩阵（A1/A2/B1/B2/C/D）完成，WAN 默认正式矩阵与 LAN 全量回归补齐；2026-12-25 最小验证完成（P1/P1B 未复现 LAN 回归、P2 窗口增大无收益）；2026-12-25 C2 写路径产品化完成（`--write-mode buffered|direct`，默认 buffered，C1 移除，验证见 §7.19）；2026-12-25 50GE 最小回归与 commit 流水线 NVMe A/B 验证完成（§7.20），NVMe 存储到存储和 10GE 扩展矩阵待做；使用常驻单
server、多连接/多会话复用路径，32 GiB 非周期随机 tmpfs 数据；netem
可行性 v2、接收端可行性诊断与 netem v3、发送侧突发丢包定位（2026-12-21）
完成：源端口均衡流 + UDP GRO 的无 netem 接收基线达到 47.0Gbps（约
48.4Gbps wire）且丢包 0–0.002%；netem 下的发送侧突发丢包已定位为
发送端 bond slave 叶子 `fq_codel` 的 CoDel AQM 丢弃（增大
`limit`/`memory_limit` 无效，放宽/关闭 CoDel 或改 `pfifo` 叶子可消除），
剩余为 netem 自身 0.01% 的 GSO 粒度丢包和接收端 NIC `rx_discards_phy`
（约 0.014–0.019%，无 netem 的 baseline 也有 0.037–0.076%）；50GE WAN
正式矩阵随后于 2026-12-24 启动，并按计划中止（保留 20 行 measured
partial raw，见 §7.12）。2026-12-24 完成 50GE WAN 仿真基线（§7.10）：`pfifo`
leaf 消除 A 端 AQM 丢弃、ring 保持 1024、预热后无 netem baseline 为
0/0/164 帧；`100/200ms × 0.01%/0.1%/1%` 6 条件诊断全部可运行，
总丢包约为 netem 注入 + B 端约 0.003%–0.018% PHY 底噪，GSO 46 分段
粒度（max gap 46/92/138）已量化。2026-12-24 随后完成 qsync 产品路径
50GE WAN 烟测（§7.11）：1 GiB 与 32 GiB 在 100ms + 0.01% 条件下均
`rc=0`、size/SHA 通过，`auto` 选择 TCP+BBR，32 GiB 为 `205.7 MiB/s`；
已启动 6 条件 × `tcp`/`quic`/`auto` × 32 GiB 正式矩阵，已按计划中止
（保留 18/18 warmup 和 20/54 measured partial raw，见 §7.12），转入单轮
优化探索；round 1/2 确认默认 TCP socket buffer 上限是主要限制，详见
§7.12；随后实现可选 `--tcp-socket-buffer` 选项（默认未启用，§7.13）
并完成 6 条件 8 GiB 产品路径小覆盖（§7.14：100ms/0.01% P16 2086.8
MiB/s、200ms/0.01% P16 1200.4 MiB/s）；随后完成 QUIC 32 GiB 稳态探索
（§7.15：N4 988.2、N8 1110.0 MiB/s，N8 相对 N4 仅 +12.3%，仍约
1 GiB/s 且扩展次线性）；round 6（§7.16）用 `--inflight-chunks 2`
验证后 N4 977.6（持平）、N8 1346.9 MiB/s（+21.3%），但 N8 接收端
CPU 升至约 7 核、RSS 约 410 MiB、UDP rcvbuf 错误 2345。50GE 完整矩阵中 32 GiB LAN 基线 39/39、优化后 TCP 流均衡子集和
2026-12-24 16 小时后台矩阵（默认 WAN 正式矩阵、调优 TCP/QUIC 6 条件、
LAN 全量回归）已完成，结果与分析见 §7.17；2026-12-25 最小验证
（P1/P1B LAN A/B、P2 QUIC 流控窗口原型）见 §7.18；50GE NVMe 存储到存储
仍受当前节点无本地 NVMe 限制未做。
2026-12-22 的 LAN 性能阶段完成 profiling、tmpfs 微基准、mmap 写路径实验、
ext4/tmpfs 与 checkpoint 对照、本地存储评估和传输层自适应 bond 流均衡：
接收端 mmap 写预分配 `.part` 消除同 inode pwrite 争用（该写路径因普通
磁盘回退随后已移除，恢复 pwrite，见 §8）；TCP 直连多连接在
源端口可影响哈希的 bond 策略（`layer3+4`/`encap3+4` 或未知策略）下自动
探测 slave 并均衡源端口，32 GiB tmpfs 下各并行度 slave 占比稳定 50/50
左右，P16 中位数 5234.2 MiB/s、REV-P8 提升 26.4%；`layer2+3`/`layer2`
等策略检测后回退默认连接；当前物理节点的 SATA/SAS-RAID 存储写带宽仅约
0.4–0.6 GB/s，不适合做 50GE 存储到存储测试，后续需本地 NVMe 节点。
产品代码保留 bond 自适应流均衡，mmap 写路径已移除；尚未修改协议、默认值或
`auto` 策略。50GE 完整实验矩阵、WAN 和 NVMe 存储到存储矩阵等环境专项暂不启动
（见 §8；独立 NVMe 单机路径最小验证见 §7.6）。
2026-12-23 完成 C1 单写者/写合并原型的 50GE tmpfs A/B（32 GiB，
P4/P8/P16/P32 正向 + REV P8，warmup 1 + measured 3，同一二进制分别
清空/设置 `QSYNC_WRITE_MODE`）：全部 `rc=0`/size/SHA 通过，但 C1 相对
buffered 回退 38.7%–46.7%（§7.8）；判定 C1 不进入默认路径、保留
opt-in 原型。随后完成 C2 同 inode 对齐 `O_DIRECT` 原型（仅
`QSYNC_WRITE_MODE=c2` 启用，默认仍 buffered）的 8 GiB loopback 验证
（§7.9）：NVMe/XFS 中 C2 相对 C0 提升 276.7%–291.5%（P4/P8/P16
6418–6963 vs 1704–1822 MiB/s），NVMe/ext4 提升 174.1%–198.1%
（3350–3365 vs 1124–1223 MiB/s），P1 基本不变；XFS/ext4 `kill -9`
续传、SHA、无 sidecar 和 direct fd 均通过。50GE tmpfs 小矩阵中 C2
自动回退 C0，与 buffered 无可见退化（±1.2% 内）。当时 C2 原型保留
opt-in、尚未修改默认值，默认化及 C1/C3 去留待决策（2026-12-25 已产品化
为 `--write-mode buffered|direct`、移除 C1、不启动 C3，见 §7.19）。
2026-12-24 的 16 小时后台矩阵补齐 50GE WAN 默认 6 条件正式矩阵、调优
TCP/QUIC 6 条件矩阵、QUIC opt7 与 TCP 32 GiB 稳态对照，并完成 50GE LAN
全量回归（§7.17）：183 measured + 61 warmup 全部 `rc=0`/size 通过、
measured SHA 通过；默认 WAN 矩阵中 QUIC N1 全条件高于 TCP P8，`auto`
全部选 TCP+BBR；调优 TCP P16+BUF32 为 884.7–2643.9 MiB/s（默认的
12.5–16.4×），调优 QUIC N8+I2 为 578.4–1358.7 MiB/s（默认的
5.3–7.7×），TCP 高 1.53–1.93×；QUIC inflight=4 与 UDP buffer 128 MiB
无吞吐收益；默认值和 `auto` 策略未改。
2026-12-25 C2 `O_DIRECT` 写路径产品化（§7.19）：`--write-mode buffered|direct`
（默认 buffered），C1 原型与 `QSYNC_WRITE_MODE` 移除；8 GiB 产品路径验证
（常驻 server 两臂、一次性 direct smoke、`send --server-socket --write-mode
direct` 拒绝检查和 XFS/ext4 `kill -9` 续传）全部通过：XFS P4/P8/P16 由
1778.1/1977.0/1917.0 升至 6076.6/6517.2/6673.6 MiB/s（+229.7%–248.1%），
ext4 由 1226.6/1187.6/1126.8 升至 3423.0/3394.3/3452.2 MiB/s
（+179.1%–206.4%），接收端 sys CPU 大幅下降；tmpfs 自动回退 buffered 且与
buffered 持平（-0.0%）；默认值、协议、meta 和续传语义未改。
2026-12-25 50GE 最小回归（§7.20）用当前二进制完成 5 次 measured 传输
（LAN 默认 TCP 3191.0、LAN 调优 QUIC 1244.6、LAN 调优 TCP P16+BUF32
direct 回退 2846.6、WAN 调优 TCP 2669.7、WAN 调优 QUIC 1363.4 MiB/s），
全部 `rc=0`/size/SHA 通过；WAN 与 16h 基线一致，tmpfs direct 回退日志
验证通过（`lan-direct` phase 因脚本未剥离 ANSI 颜色码被误标失败）。
独立 NVMe commit 流水线真实磁盘 A/B（§7.20）32 行全部通过：buffered
模式 current 相对无流水线 control，XFS 1944.3 vs 1436.7（+35.3%）、
ext4 1191.1 vs 1058.0（+12.6%）；direct 模式基本无差异（0.0%/+0.7%）；
保留当前 `receiver.rs` 流水线，不改默认值。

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
  - 发送侧突发丢包定位（txdiag）：`experiments/results/m9-hb-50ge-txdiag-20261221/`
  - 50GE LAN profiling 基线复现：`experiments/results/m9-hb-50ge-perfdiag-20261221/`
  - 插桩 profiling：`experiments/results/m9-hb-50ge-perfdiag-20261221-prof/`
  - tmpfs 写路径微基准：`experiments/results/m9-hb-50ge-perfbench-20261222/`
  - 写路径磁盘/tmpfs 对照：`experiments/results/m9-hb-50ge-diskopt-20261222/`
  - checkpoint 与 tmpfs 32 GiB 对照：`experiments/results/m9-hb-50ge-diskopt2-20261222/`
  - bond 流均衡基线/均衡：`experiments/results/m9-hb-50ge-balance-20261222/`
  - 写路径 C1 A/B（buffered/c1）：`experiments/results/m9-hb-50ge-c1-20261223/`
  - 写路径 C2 NVMe A/B（XFS/ext4）：`experiments/results/m9-nvme-c2-20261223/`、
    `experiments/results/m9-nvme-c2-ext4-20261223/`
  - 写路径 C2 50GE tmpfs 回退回归：`experiments/results/m9-hb-50ge-c2-regress-20261223/`
  - 写路径 C2 产品化（`--write-mode`）NVMe/tmpfs 验证：`experiments/results/m9-nvme-c2-product-20261225/`
  - 50GE WAN 仿真基线（leaf/PHY 诊断 + 6 条件）：`experiments/results/m9-hb-50ge-wan-sim-20261224/`
  - 50GE WAN qsync 产品路径烟测：`experiments/results/m9-hb-50ge-wan-smoke-20261224/`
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
    rate 50gbit 丢 **0.1986%**（qdisc drop 78、max gap 92），其中约
    56,600 个分段在 netem Sent 与发送端 bond tx 之间缺失（旧快照把
    slave root `mq` 与叶子 `fq_codel` 的 dropped 重复相加为 2,462；
    txdiag 复核确认实为 1,231 个 GSO skb 的叶子 fq_codel CoDel AQM
    丢弃，见 §3.4）；B 端 UDP 错误 0、`rx_drop` 0。报价 51.86Gbps 时
    丢 2.2448%（qdisc drop 79；netem Sent 37.039M pkt vs A bond tx
    36.215M pkt），接收端本身仍无错误。该结果在 txdiag 中已定位到
    发送端 bond slave 叶子 qdisc。
  - **发送侧突发丢包定位（2026-12-21，txdiag，§3.4）**：8 个试例逐项
    账目精确闭合：`总丢失 = netem dropped(GSO skb)×46 + A 叶子
    fq_codel dropped(GSO skb)×46 + B rx_discards_phy`（残差 0 或 -1
    分段）。叶子丢弃是 CoDel AQM（`drop_overlimit=0`、
    `drop_overmemory=0`、`ecn_mark=0`），分布在 A 全部 16 个活跃
    TX queue（tx-0..tx-15）；A mlx5 `tx_queue_dropped`/`stopped`/
    `cqe_err`/`recover` 均为 0。增大叶子缓冲到 `limit=100000`、
    `memory_limit=512MB` 仍有 230 个 skb 丢弃；把 CoDel 放宽为
    `target=50ms`/`interval=500ms` 或改用 `pfifo` 叶子后叶子丢弃归零。
    关闭 A 叶子 AQM 后剩余丢失约 0.025–0.029%（netem 0.01% GSO 粒度
    丢包 + B `rx_discards_phy` 0.014–0.019%）；baseline 也有
    12,304/25,552 帧 B PHY 丢弃（0.037%/0.076%），B 主机栈 UDP/
    `rx_dropped`/softnet 均为 0。
  - 因此 50GE WAN 正式矩阵仍暂不启动：接收端无 netem 基线已通过，
    发送侧突发丢包已定位为 A 叶子 `fq_codel` CoDel AQM（可配置消除），
    但剩余 netem 0.01% 的 GSO 46 分段丢包语义和 B 端 NIC
    `rx_discards_phy`（0.014–0.019%，baseline 更高）仍未满足正式 WAN
    矩阵的干净基线要求；本报告不给出 50GE WAN qsync 结论。
- **16 小时后台矩阵（2026-12-24，§7.17）**：完整默认 WAN 6 条件正式矩阵
  与 LAN 全量回归完成（183 measured + 61 warmup 全部通过）。调优 TCP
  P16+BUF32 在 6 条件为 **884.7–2643.9 MiB/s**（默认 TCP 的
  12.5–16.4×），调优 QUIC N8+I2 为 **578.4–1358.7 MiB/s**（默认 QUIC
  的 5.3–7.7×），TCP 高 1.53–1.93×；QUIC `inflight=4` 与两端 UDP
  buffer 128 MiB 无吞吐收益（N8 仍约 1.35 GiB/s，UDP 128 可消除
  rcvbuf 错误）。默认 WAN 矩阵中 QUIC N1 全条件高于 TCP P8，`auto`
  全部选 TCP+BBR；D LAN 回归 TCP REV +13.9%、FWD +1.8%、P8 +15.4%，
  但 P32 -6.0%、QUIC N8/N16 相对 2026-12-18 基线 -8.7%/-12.6%，需
  A/B 复核。本矩阵未修改产品代码、默认值或 `auto` 策略；`auto` 在两端
  支持 BBR 时均选择 TCP+BBR（`auto_bbr=true`）。
- **最小验证（2026-12-25，§7.18）**：P1/P1B 用旧二进制
  `a018e949...` 与当前二进制 `24a7ba4a...` 在 50GE LAN 做同轮 A/B
  （P1 为 16 GiB 三 case、old/new 各 warmup 1 + measured 2；P1B 为
  32 GiB 仅 QUIC N8/N16、各 warmup 1 + measured 1，全部
  `rc=0`/size/SHA 通过）：P1 new/old 为 QUIC N8 -1.5%、N16 -3.9%、
  TCP P32 +0.4%，P1B 为 QUIC N8 -1.5%、N16 +0.8%，未复现 D 的
  -8.7%/-12.6%，当前默认路径无代码回归，无需修改产品代码；本会话
  old/new 两臂 QUIC 绝对吞吐均降至约 1.24–1.37 GiB/s（低于
  12-18/D），属会话/节点状态差异。P2 QUIC 流控窗口原型（仓库外副本，
  环境变量 `QSYNC_QUIC_WINDOW_MIB`）在 100ms/0.01%/50gbit、16 GiB、
  N8 P32 inflight=2 下对比窗口 32/8/32、64/16/64、128/32/128 MiB：
  measured 中位数 1294.4/1176.1/1171.3 MiB/s（64/128 相对 32 为
  -9.1%/-9.5%），RSS 与 UDP rcvbuf 错误显著增加；窗口增大无收益，
  冻结 QUIC 调参，不新增 `--quic-window`，推荐
  `--quic-connections 8 --parallel 32 --inflight-chunks 2`。显式高 BDP
  调优用法已写入用户指南，默认值/`auto` 不变。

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
  旧快照 slave qdisc drop 重复计数为 2,462；txdiag 复核为 1,231 个
  GSO skb 的叶子 `fq_codel` CoDel AQM 丢弃，见 §3.4；51.86Gbps 试例
  37.039M vs 36.215M），即发送侧 bond slave 叶子 qdisc 的突发丢包，
  而非接收端。
- **GSO 丢包粒度**：loss-only/rate/delay-loss 试例的接收端 max gap 为
  46（偶尔 92），qdisc 丢包计数约 70–84 个 GSO 包；与低速率验证的
  506 分段 = 11×46 一致。netem 0.01% 对应约 0.01% 的字节/分段比例，
  但每次丢包约 64KB 突发，而非逐 MTU 独立丢包。
- **结论**：测试机接收端在“均衡流 + UDP GRO + 47Gbps payload（约
  48.4Gbps wire）”下达到约 97% 50GE 且无丢包，接收可行性通过；但
  netem 在 50Gbit delay/rate 整形下存在发送侧 bond slave 叶子 qdisc
  的突发丢包（§3.4 已定位为 `fq_codel` CoDel AQM；0.03–0.2% @47Gbps，
  2.2% @52Gbps 报价）和 GSO 46 分段丢包粒度，仍不足以作为 50GE WAN
  正式 qsync 矩阵的干净损伤基线。下一步需确认 GSO 丢包语义、B 端
  NIC `rx_discards_phy` 与 AQM 配置方案，或改用硬件损伤仪/更高性能
  仿真；本轮不启动 50GE WAN 正式矩阵。

### 3.4 发送侧突发丢包定位（2026-12-21，`m9-hb-50ge-txdiag-20261221/`）

- **方法**：在 A 端用完整 `tc -j -s qdisc`（逐 qdisc）、`ethtool -S`
  （聚合 + 每 TX/RX queue）、`/sys/class/net/*/statistics`、softnet、
  UDP SNMP 和 netdev 快照，复现 P32 源端口均衡流 + UDP GRO 的
  baseline、delay/loss、delay-only 和叶子 qdisc 对照；使用既有
  `gsosend2`/`gsorecv3`，未改产品代码或默认值。临时改动结束后恢复。
- **账目**：8 个试例逐项闭合（残差 0，baseline 为 -1 分段）：

  `总丢失分段 = netem dropped(GSO skb)×46 + A 叶子 fq_codel drops(GSO skb)×46 + B rx_discards_phy`

| 试例 | 总丢失（分段，%） | netem drop skb (seg) | A 叶子 drop skb (seg) | B `rx_discards_phy` |
|---|---:|---:|---:|---:|
| baseline（r1） | 25,552（0.0761%） | 0 | 0 | 25,553 |
| baseline_r2 | 12,304（0.0366%） | 0 | 0 | 12,304 |
| delay_loss_r1 | 55,610（0.1668%） | 61（2,806） | 1,063（48,898） | 3,906 |
| delay_loss_r2 | 18,827（0.0561%） | 79（3,634） | 235（10,810） | 4,383 |
| delay_only_r1 | 21,545（0.0642%） | 0 | 350（16,100） | 5,445 |
| bigfq_delay_loss | 20,756（0.0618%） | 88（4,048） | 230（10,580） | 6,128 |
| aqmoff_delay_loss | 9,652（0.0289%） | 68（3,128） | 0 | 6,524 |
| pfifo_delay_loss | 8,403（0.0250%） | 80（3,680） | 0 | 4,723 |

- **发送侧根因**：旧 `snapshot.py` 的 `a_qdisc_drops` 把 slave root
  `mq` 和叶子 `fq_codel` 的 `dropped` 重复相加，实际叶子丢弃约为其一半；
  叶子丢弃的 `drop_overlimit=0`、`drop_overmemory=0`、`ecn_mark=0`，
  说明是 `fq_codel` 的 CoDel AQM 丢弃，而非内存/队列长度溢出。丢弃发生
  在 A 全部 16 个活跃 TX queue（`tx-0..tx-15`，XPS 对应 CPU 32–47；
  每 slave 8 个队列，每队列约 2.08–2.10M 分段，各队列 10–99 个 skb），
  无单队列热点；A mlx5 `tx_queue_dropped`、`tx_queue_stopped`、
  `tx_cqe_err`、`tx_recover`、`tx_queue_wake` 的 delta 均为 0，A slave
  `tx_packets` 与 qdisc root `packets` 一致。
- **对照**：`bigfq_delay_loss`（叶子 `limit=100000`、
  `memory_limit=512MB`，保留默认 `target=5ms`/`interval=100ms`）仍有
  230 个 skb 叶子丢弃（与 r2 的 235 同量级），进一步排除内存上限；
  `aqmoff_delay_loss`（`target=50ms`、`interval=500ms`）和
  `pfifo_delay_loss`（`pfifo limit=1000000`）叶子丢弃均为 0。即 netem
  延时/突发释放使叶子队列 sojourn 超过 5ms，触发 CoDel 丢弃 GSO skb；
  增大缓冲无效，需放宽/关闭 CoDel、改用无 AQM 叶子或平滑 netem 释放。
- **残余接收端丢包**：关闭 A 叶子 AQM 后总丢失仍为 0.025–0.029%：
  netem 自身 0.01% loss 仍按约 64KB GSO skb 粒度丢（68–80 skb×46 =
  3,128–3,680 分段），叠加 B NIC `rx_discards_phy`（4,723–6,524 帧，
  0.014–0.019%；`rx_prio0_discards` 同值，伴随 B `tx_global_pause`
  50–164 帧和 `rx_buffer_passed_thres_phy` 增长）。B 主机栈
  `rx_dropped`/UDP `RcvbufErrors`/softnet dropped 均为 0；A bond tx 与
  B rx 的差值（如 3,926/4,407/5,456/6,147/6,535/4,738）与对应
  `rx_discards_phy` 吻合（差值来自非测试帧/快照时点）。baseline 两轮
  B PHY 丢弃为 25,553/12,304 帧；旧 rxdiag 未采集该计数，需后续单独
  定位 B 端 NIC 接收缓冲/阈值行为。GSO 粒度仍为 46 分段（max gap
  46/47/48，偶发 92）；B PHY 丢弃为逐帧、gap 小而分散。
- **结论**：旧“qdisc 外发送侧/链路突发丢包”已定位为发送端 bond slave
  叶子 `fq_codel` 的 CoDel AQM 丢弃；可通过叶子 qdisc 配置消除。50GE
  WAN 正式矩阵仍暂不启动，剩余待决项为 netem 0.01% 的 GSO 46 分段
  丢包语义、B 端 `rx_discards_phy`（0.014–0.076%）及正式矩阵采用何种
  netem/叶子配置。raw 目录含 `summary.md`、`results_txdiag.json`、
  `results_txdiag_followup.json`、`run.log`、`run_followup.log`、
  `txdiag_snapshot.py`、`run_txdiag.py`。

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

## 7. 50GE LAN 性能优化（2026-12-22）

### 7.1 profiling：预分配与接收端写路径

- **基线复现**：32 GiB tmpfs，TCP+BBR，HEAD `1456945` 静态 musl；
  FWD P1/P8/P16/P32 + REV P1/P8（profiling 阶段加入 P4）18/18 正式 run
  `rc=0`、size 通过，run1 SHA 通过；传输阶段中位数 FWD P1 1020.6、
  P8 3653.3、P16 2958.5、P32 2453.6、REV P1 880.2、REV P8 2366.7 MiB/s。
- **插桩 profiling**（临时源码未入库；统计 prepare/frame/BLAKE3/write/
  commit/finish 耗时，raw 见 `m9-hb-50ge-perfdiag-20261221-prof/`）：
  8 个 case（FWD P1/P4/P8/P16/P32、REV P1/P4/P8）warmup 1 + 正式 2 次
  重复，全部 `rc=0`/size 通过，run1 SHA 通过。measured 中位数：

| case | wall_s | xfer_s | mib_s (MiB/s) | prepare_s (fallocate) |
|---|---:|---:|---:|---:|
| FWD-P1 | 38.77 | 30.70 | 1068.9 | 7.78 |
| FWD-P4 | 17.70 | 9.60 | 3415.3 | 7.80 |
| FWD-P8 | 16.98 | 8.93 | 3670.3 | 7.76 |
| FWD-P16 | 19.41 | 11.28 | 2906.3 | 7.84 |
| FWD-P32 | 21.41 | 13.33 | 2458.1 | 7.80 |
| REV-P1 | 44.22 | 33.71 | 972.3 | 10.24 |
| REV-P4 | 23.90 | 13.13 | 2495.6 | 10.48 |
| REV-P8 | 24.98 | 14.04 | 2332.7 | 10.65 |

- **结论**：
  - 端到端 wall 的固定额外开销是 `prepare` 中对 32 GiB tmpfs 文件执行
    `fallocate` 预分配并分配/清零页（正向 7.7–7.9 s，反向 10.2–10.7 s）；
    `prepare_sync_all`/`prepare_meta`/`finish` 约 0。
  - 高并行瓶颈是接收端同一 inode 并发 `pwrite` 争用，不是 BLAKE3 或网络
    读取：`write_data` 每 worker 在 P1/P4/P8/P16/P32 为 6.83/2.54/4.55/
    8.86/11.99 s，P16/P32 中占 worker 时间约 79%/90%；接收端 sys CPU 随
    并行度从 FWD P1 的 24.9 s/32 GiB 升至 P8 54.7、P16 93.4、P32 117.7 s；
    `next_frame` 随 P 近似线性下降，`commit_total` 仅 0.26–0.61 s，
    `wait_commit` 每 worker 0.03–0.34 s，checkpoint 不是该场景主瓶颈。
  - FWD 与 REV 的差异除方向性外，还受接收端节点内存 NUMA 状态影响：
    REV 接收端 `write_data`（P8 9.03 vs FWD 4.55 s）和预分配（10.2–10.7
    vs 7.7–7.9 s）更慢，测试前发送/接收两端可用内存不对称，后续需在
    清洁/对称环境复测。

### 7.2 tmpfs 写路径微基准与 mmap 实现

- **4 GiB 微基准**（两端一致，CPU 绑定同一 NUMA 16 CPU；`m9-hb-50ge-perfbench-20261222/`）：
  - `fallocate` 4 GiB 约 0.93–0.96 s（约 4.2 GiB/s）；`ftruncate` 约 0.1 ms。
  - 同一预分配文件 `pwrite` 1 MiB 块：T1 0.80–0.84 s（4.9–5.1 GiB/s），
    T4–32 平台 1.10–1.18 s（3.5–3.7 GiB/s），sys CPU 从 0.8 s 涨至
    15.7–16.7 s；16 MiB 块 T4–32 wall 1.23–1.29 s（3.2–3.3 GiB/s）。
  - 每线程独立文件 `pwrite`：T4–32 0.50–0.55 s（7.5–8.2 GiB/s），sys
    按线程近似线性增长，确认同 inode 锁竞争。
  - 预分配 + mmap `MAP_SHARED` memcpy：T8/T16/T32 wall 0.39/0.38/0.41 s
    （10.4/10.8/10.1 GiB/s），sys 约 2.6–5.6 s；T1 1.16 s（3.5 GiB/s，
    缺页主导）。`MAP_POPULATE` 额外 1.27–1.31 s/4 GiB，无净收益。
  - sparse（仅 `ftruncate`）mmap T8–16 仅 0.89–1.19 s（3.5–4.6 GiB/s），
    sparse pwrite 1.5–2.2 s；简单跳过 `fallocate` 会把成本搬进传输且加重
    争用，不建议。
- **实现**（历史实验实现，2026-12-22 随后移除）：`crates/qsync-core/src/fileio.rs`
  曾新增 Linux `MappedWriter`（`mmap(MAP_SHARED)` + 偏移 copy + Drop
  `munmap`）与 `OutputWriter::{Pwrite, Mmap}`；`crates/qsync-core/src/transfer/receiver.rs`
  在 `!already_committed && parallel > 1 && file_is_allocated` 时优先
  mmap 写预分配 `.part`，否则回退 `pwrite`；P1 保持 pwrite。提交不变量
  不变：worker 写数据后仍经 `fdatasync` → bitmap/hash → meta 原子写 →
  `ACK_COMMIT`，最终 `sync_all` → rename → fsync 目录。fmt/clippy/测试通过。
- **文件系统限制**：8 GiB 对照中 mmap 在 root ext4 上使 FWD-P8/P16 比
  pwrite 慢 6–9%，且接收端 sys CPU 明显增加；该实现只对 tmpfs/高速页缓存
  有收益，未验证 NVMe，且把普通磁盘目标也带入 mmap。按通用工具优先原则，
  最终移除 mmap 写路径并恢复默认 `pwrite`，不再做 tmpfs/ramfs 专项门控。

### 7.3 磁盘/tmpfs 对照与 checkpoint 实验

- **本地存储评估**：测试节点为物理机，1 个 MegaRAID 控制器导出 3 个
  SCSI RAID Virtual Drive：root ext4（SSD 盘阵）buffered
  write+fdatasync 约 370–400 MiB/s；另两个 XFS HDD 盘阵约 400–600 MiB/s
  写、0.67–1.74 GB/s 原始读；无本地 NVMe、无 NFS/CIFS/Ceph/iSCSI 等
  网络存储，FC HBA 全部 Linkdown。当前环境明显低于 50GE 线速
  （6.25 GB/s，iperf3 5616.7 MiB/s），不适合做 50GE 存储到存储性能测试；
  仅适合 tmpfs 网络/内存上限和慢盘场景。后续 50GE 存储测试应换用本地
  直连 NVMe（持续写 ≥6 GB/s、读 ≥7 GB/s，避免 write-through RAID VD）。
- **写路径 8 GiB 对照**（`m9-hb-50ge-diskopt-20261222/`；表中为 measured
  `mib_s`/`wall_s`，源在 tmpfs、目标 tmpfs 或 root ext4）：

| 目标/二进制 | FWD-P1 | FWD-P8 | FWD-P16 | REV-P8 |
|---|---:|---:|---:|---:|
| ext4 + baseline pwrite | 291.2 / 28.44 | 401.3 / 20.71 | 383.2 / 21.68 | 395.9 / 20.98 |
| ext4 + mmap 候选 | 276.6 / 29.92 | 366.2 / 22.82 | 360.1 / 23.21 | 402.5 / 20.78 |
| tmpfs + baseline | 891.4 / 11.39 | 3169.4 / 4.76 | 2836.9 / 5.10 | 3284.5 / 4.71 |
| tmpfs + mmap 候选 | 1031.3 / 10.18 | 3481.2 / 4.79 | 3351.1 / 4.88 | 3702.3 / 4.64 |

- **checkpoint 与 32 GiB tmpfs mmap**（`m9-hb-50ge-diskopt2-20261222/`；
  ext4 目标 8 GiB，默认 checkpoint 16 MiB/100 ms 对照 64 MiB/500 ms、
  256 MiB/2 s；`ext4-srcdst` 源与目标均在 root ext4）：

| 配置 | FWD-P1 | FWD-P8 | REV-P8 |
|---|---:|---:|---:|
| ext4 cp16 (16 MiB/100 ms) | 302.1 / 27.42 | 386.3 / 21.51 | 393.8 / 21.09 |
| ext4 cp64 (64 MiB/500 ms) | 298.0 / 27.79 | 419.3 / 19.84 | 423.0 / 19.65 |
| ext4 cp256 (256 MiB/2 s) | 283.5 / 29.19 | 364.7 / 22.76 | 380.2 / 21.84 |
| ext4 srcdst（源+目标 ext4，cp16） | 279.2 / 29.63 | 393.6 / 21.11 | 400.9 / 20.73 |

- 32 GiB tmpfs + mmap（`tmpfs-mmap-32g`）：FWD P8 4129.5/16.73、
  P16 4765.3/15.65、P32 3905.9/17.38、REV P8 3187.7/21.83（全部 size/SHA
  通过）。相对 7.1 的 profiling 基线，FWD P16/P32 传输阶段分别提升约
  64%/59%、wall 降低约 19%/19%，REV P8 传输 +37%/wall -12.6%（P8 +12.5%/
  wall -1.5%）；但单次测量，需与本报告 §7.4 的重复实验一起看。32 GiB
  tmpfs 的 `prepare` 预分配约 8.8–9.0 s（FWD）/11.5 s（REV），仍是 wall
  固定开销。
- **结论**：mmap 对 tmpfs/高速页缓存写有效，对磁盘目标无效且回退；ext4
  目标当前受约 0.37–0.5 GB/s 磁盘限制；cp64 对 P8/REV-P8 有约 +7–8%
  迹象但单次噪声约 ±4–5%，cp256 明显更差（-4–6%）；P1 对 checkpoint
  阈值不敏感（单连接 worker 完成后 `idle_workers` 立即触发 commit，
  `wait_for_commit` 期间无法处理下一 chunk）。cp16/cp64 交错重复和减少
  meta 原子写/目录 fsync 等环境专项暂不启动；单连接 commit 与下一 chunk
  重叠已作为通用原型在 `receiver.rs` 实现（2026-12-22：worker 登记
  pending 后继续接收下一 chunk，coordinator 在 `fdatasync` 和 meta 持久化
  后发送 `ACK_COMMIT`；仅 loopback 测试，未做 50GE 复测，默认 checkpoint
  不变）。磁盘写保持 buffered `pwrite`+`fdatasync`，不要用
  O_DIRECT（单流 O_DIRECT 写仅约 134 MB/s，远低于 buffered 400–600 MB/s）。

### 7.4 bond 偏斜与流均衡验证

- **偏斜基线**（`m9-hb-50ge-balance-20261222/baseline/`，32 GiB tmpfs +
  mmap，bond `layer3+4`，21 个 measured + 5 warmup，全部 `rc=0`/size
  通过，run1 SHA 通过；发送端 slave `tx_bytes`/传输 elapsed）：

| case | 中位 mib_s (MiB/s) | min–max | 最忙 slave 中位 |
|---|---:|---:|---:|
| FWD-P4 ×3 | 2959.8 | 2759.6–2991.0 | 19.19 Gbps（最大份额 50.2–100.0%） |
| FWD-P8 ×5 | 4589.6 | 4026.5–4841.3 | 22.86 Gbps（最大份额 51.2–69.6%） |
| FWD-P16 ×5 | 5023.8 | 4560.1–5221.9 | 24.27 Gbps（最大份额 53.0–61.3%） |
| FWD-P32 ×3 | 4020.7 | 3849.3–4096.7 | 19.92 Gbps（最大份额 50.5–59.1%） |
| REV-P8 ×5 | 3465.9 | 2401.5–4303.7 | 21.16 Gbps（最大份额 61.8–80.9%） |

  P8/P16/P4 的偏斜与吞吐相关：多个 run 最忙 slave 接近 24–25 Gbps 上限；
  P16 从 4560.1（61/39）提升到 5221.9（53/47）时吞吐同步上升。P32 已基本
  50/50 但吞吐更低，说明 32 worker 在 16 CPU 上过载；REV-P8 除偏斜外还有
  接收端内存/NUMA 波动。

- **传输层自适应均衡实现**（`crates/qsync/src/flow_balance.rs`，接入
  `crates/qsync/src/client/transport.rs` 直连 TCP 的 `connect_streams`；不改帧格式/
  控制协议）：
  - 仅对 `parallel > 1` 的直连 TCP 生效；由路由源 IP 找 egress 接口，
    再读 `/sys/class/net/<if>/bonding/{slaves,xmit_hash_policy}` 判断多
    slave bond。
  - 按策略自适应：`layer3+4`/`encap3+4` 以及未知策略用源端口探测；
    `layer2+3`/`encap2+3`、`layer2`/`layer1`/`vlan+srcmac` 因源端口无法
    影响哈希而检测后直接回退原 connector；非 Linux、sysfs/proc 不可读或
    无法找到可均衡候选时同样回退。
  - 用绑定路由源 IP 与候选源端口的 512 B UDP 探测包和 `/proc/net/dev`
    slave `tx_bytes` 增量识别每个候选流所属 slave；源端口从 20000–29999
    非 ephemeral 池（按时间/pid 旋转）选取，按连接数目标均分各 slave，
    一个 slave 候选不足时尽量向其余 slave 均衡；TCP 用 libc nonblocking
    `connect`+`poll` 绑定源 IP/端口并保留超时，端口冲突/绑定失败回退
    普通 ephemeral 连接。探测方式先在 `layer3+4` 上核对 24/24 个源端口
    的 UDP 映射与真实 TCP 流映射一致。
- **均衡结果**（`m9-hb-50ge-balance-20261222/balanced/`，同矩阵 21
  measured + 5 warmup，全部 `rc=0`/size 通过，run1 SHA 通过；结束后 bond
  恢复 `layer2`）：

| case | baseline 中位 | balanced 中位 | 变化 | baseline 最大 slave 份额 | balanced 最大 slave 份额 |
|---|---:|---:|---:|---:|---:|
| FWD-P4 | 2959.8 | 3193.9 | +7.9% | 50.2–100.0% | 50.3–53.7% |
| FWD-P8 | 4589.6 | 4881.2 | +6.4% | 51.2–69.6% | 50.3–52.1% |
| FWD-P16 | 5023.8 | 5234.2（max 5290.8） | +4.2% | 53.0–61.3% | 50.3–51.1% |
| FWD-P32 | 4020.7 | 4278.3 | +6.4% | 50.5–59.1% | 50.4–51.2% |
| REV-P8 | 3465.9 | 4382.0 | +26.4% | 61.8–80.9% | 50.2–53.6% |

- 均衡后所有 run 的 slave 占比稳定在约 50/50，最忙 slave 中位降至
  14.53/21.65/23.24/18.98/19.72 Gbps；FWD-P16 中位达到 5234.2 MiB/s，
  约为 4×pinned iperf3 链路基线 5616.7 MiB/s 的 93%，剩余差距主要来自
  接收端 CPU/调度成本；REV-P8 提升 26.4%。产品默认值、协议和 `auto`
  策略未改。
- **边界**：`layer2+3`/`encap2+3` 只使用 MAC 和 IP，源端口不参与哈希；
  本实现不自动配置或绑定额外源地址，检测到这些策略后回退默认 connector，
  不强行绑定端口；`layer2`/`layer1`/`vlan+srcmac` 同样回退。

### 7.5 基于已有原始数据的通用瓶颈提取（2026-12-22）

- **范围**：只读汇总已有 raw（`m9-hb-50ge-perfdiag-20261221-prof/`、
  `m9-hb-50ge-perfbench-20261222/`、`m9-hb-50ge-diskopt-20261222/`、
  `m9-hb-50ge-diskopt2-20261222/`、`m9-hb-50ge-balance-20261222/`、
  `m9-hb-50ge-formal-pinned-20261218T055956Z/`），不新增实验、不改产品
  代码和默认值。多数性能配置重复 2–5 次，磁盘对照和微基准为单次，存在
  约 ±4–5% 噪声；没有 NVMe 数据。
- **通用瓶颈与优先级**：
  1. **接收端单文件并发写争用（证据最强，通用）**：32 GiB tmpfs 插桩
     profiling 中 `write_data` 每 worker 在 P1/P4/P8/P16/P32 为
     6.83/2.54/4.55/8.86/11.99 s，P16/P32 占 worker 时间约 79%/90%；
     接收端 sys CPU 中位约 28→35→62→104→131 s（FWD P1→P32），用户 CPU
     基本恒定约 10.2–11.1 s；传输吞吐 P8 3670 > P16 2906 > P32 2458
     MiB/s。4 GiB 微基准中每线程独立文件 pwrite T4–32 达 7.5–8.2 GiB/s，
     同文件仅 3.5–3.7 GiB/s 且 sys 随线程线性增长，确认是同 inode 争用，
     不是内存/NUMA 上限。任何 `parallel > 1` 写同一目标文件的路径都可能
     遇到，但当前慢盘（0.4–0.6 GB/s）会掩盖它，NVMe 上是否暴露需后续
     最小验证；缓解方向（减少同文件并发写/合并写）尚未实现。mmap 仅对
     内存文件系统有效且 ext4 回退 6–9%，已移除，不重新采用。
  2. **提交/checkpoint 在真实存储上的串行成本（方向明确，证据有限）**：
     tmpfs 上 `commit_total` 仅 0.26–0.61 s/32 GiB、`wait_commit` 每 worker
     0.03–0.34 s，不是瓶颈。8 GiB ext4 单次对照中 cp64/500 ms 的 FWD/REV
     P8 为 419.3/423.0 MiB/s，高于 cp16 的 386.3/393.8（+8.5%/+7.4%），
     但同配置前批为 401.3 MiB/s，噪声约 ±4–5%；cp256 下降 4–6%，P1 对
     阈值不敏感（302.1/298.0/283.5，单连接完成后立即触发 commit 并等待）。
     说明慢存储下 `fdatasync`/提交频率可能限制多连接吞吐，且单连接无法
     与下一 chunk 重叠；通用 commit 等待流水线原型目前只有 loopback 测试，
     需在常规磁盘路径验证收益和 `fdatasync → bitmap/hash → meta →
     ACK_COMMIT` 不变量，默认 checkpoint 不变。
  3. **QUIC 用户态处理与多连接接收缓冲（证据强，已知，未启动）**：
     32 GiB 50GE LAN 下 QUIC N=1 正向 494–505 MiB/s，N=4/8/16 为
     1695.4/2098.8/1916.1 MiB/s；N=8 有 6188 次 `UdpRcvbufErrors`，N=16
     增至 242222 次并回落；接收端用户 CPU N=1 为 64.6 s/32 GiB，而 TCP
     P8 为 13.3 s。这是产品 QUIC 数据面的通用扩展瓶颈（用户态加密/包处理
     与 UDP 缓冲），不依赖 50GE；默认仍 N=1，P2/P3 暂不启动。
  4. **预分配固定开销（tmpfs 特有，非通用目标）**：32 GiB tmpfs
     `fallocate` 占 7.7–10.7 s，是端到端 wall 最大固定开销；ext4 上端到端
     额外开销约 0.29–0.31 s。微基准 `ftruncate` 约 0.1 ms，但 sparse
     pwrite/mmap 明显更慢（例如 pwrite T1 1.50–1.54 s vs 预分配
     0.80–0.84 s/4 GiB），跳过预分配会把成本转嫁到传输并加重争用。
     结论是保留预分配，不为 tmpfs 加专用门控或改默认。
  5. **发送端读取与 BLAKE3（不是主瓶颈）**：发送端每 worker `read`/
     `checksum` 随并行度线性下降（FWD P1 10.2/10.6 s → P32 0.41/0.35 s），
     `write_frame` 随 P 增长为接收端反压导致的 socket 阻塞；接收端用户
     CPU 恒定约 10–11 s/32 GiB。TCP 路径无需改发送端或哈希实现。
  6. **LAG 流均衡（已产品化，剩余边界明确）**：均衡 A/B 均使用当时的
     mmap 候选二进制（`tmpfs + mmap`），FWD P4/P8/P16/P32 与 REV P8 相对
     基线提升 +7.9%/+6.4%/+4.2%/+6.4%/+26.4%，最大 slave 份额降至约
     50–54%；均衡后 FWD-P32 仍低于 P16（4278.3 vs 5234.2 MiB/s），剩余
     限制是接收端写争用/16 CPU 上 32 worker 过载，而非 LAG 哈希。该数值
     不能直接代表已恢复 `pwrite` 的产品路径；`layer2+3`/`layer2` 仍按设计
     回退，不扩展 LAG 策略。
  7. **存储上限与环境现象（不作通用结论）**：当前节点写仅 0.4–0.6 GB/s、
     无本地 NVMe；ext4 8 GiB 端到端 291–423 MiB/s；单流 O_DIRECT 写约
     134 MB/s，远低于 buffered 400–600 MB/s；REV 额外波动与接收端 NUMA
     内存不对称有关。这些只说明当前环境不适合 50GE 存储到存储矩阵，不能
     用来推导 NVMe 或通用默认值。
- **带入后续的通用项**：优先在常规磁盘/NVMe 上做最小验证（`pwrite`
  正确性、续传/提交不变量、P1/P4/P8/P16、commit 流水线原型、预分配与
  `fdatasync` 行为）；若 NVMe 复现同 inode 并发写争用，再评估减少并发写/
  合并写的通用方案（保持 ACK 前持久化顺序和内存有界）。环境专项继续按
  §10.5 与报告 §8 暂不启动。

### 7.6 独立 NVMe 存储路径最小验证（2026-12-22）

- **范围与边界**：在独立 NVMe 节点做单机 loopback 最小验证；源为 tmpfs
  中 8 GiB 非周期随机数据，目标为 2×NVMe RAID0（`md0`）+ XFS，sender/
  server 绑定到 NVMe 所在 NUMA 的 48 个逻辑 CPU，4 GiB 写微基准绑定
  16 个逻辑 CPU。二进制为 HEAD `35cb0e7` 静态 musl，走默认 `pwrite`
  写路径和 commit 流水线，TCP 直连 loopback。结果只代表单节点
  NVMe RAID0/XFS 存储路径，不涉及 50GE 网络，也不代表单裸盘或 ext4；
  均为单次最小测量，不用于修改默认值。raw 在
  `experiments/results/m9-nvme-min-20261222/`。
- **已有覆盖与回归**：`cargo test --workspace` 全部通过（含
  `transfer_loopback` 12 项：`ack_commit_is_sent_only_after_meta_is_persisted`、
  commit 与下一 chunk 流水线、`inflight=1` 解除阻塞、已提交 chunk 幂等
  重传、hard_link 回退续传等；以及真实二进制 e2e 的续传、rename 残局、
  多连接和常驻 server）。本次在真实 NVMe 上补充 8 GiB 端到端、kill -9
  续传、SHA-256 与无 sidecar 检查。
- **8 GiB qsync loopback**（qsync 速率取内部 sent elapsed；wall 含
  SSH 启动/结束；CPU 来自 `/usr/bin/time -v`）：

| P | MiB/s | wall s | client user/sys s | server user/sys s | server CPU |
|---|---:|---:|---:|---:|---:|
| 1 | 1180.7 | 7.265 | 1.72 / 4.47 | 1.69 / 6.67 | 120% |
| 4 | 1665.5 | 5.242 | 1.99 / 3.69 | 1.92 / 15.51 | 353% |
| 8 | 1847.0 | 4.759 | 2.05 / 3.56 | 1.77 / 33.05 | 781% |
| 16 | 1774.9 | 4.942 | 1.99 / 3.49 | 1.84 / 65.11 | 1444% |

  P1→P8 提升 56.4%，P16 相对 P8 下降 3.9%；接收端 user CPU 保持
  1.69–1.92 s，sys CPU 从 6.67 s 增至 65.11 s（约 9.8×）；P16 平均约
  14.4 个核，低于绑定的 48 个逻辑 CPU，限速不是 CPU 饱和。
- **4 GiB NVMe pwrite 微基准**（预分配，16 MiB 块，T=1/4/8/16/32）：
  - 同文件 `pwrite`：2254.3/2236.0/2145.7/2205.4/2194.1 MiB/s，基本
    停在约 2.2 GiB/s；1 MiB 块为 2155–2248 MiB/s；总 sys CPU 从 1.89 s
    增至约 25.9 s（T16 1 MiB）/14.7 s（T32 16 MiB）。
  - 每线程独立文件 `pwrite`：2261.6/8322.2/14461.7/16555.6/10489.2 MiB/s
    （16 MiB）；1 MiB 块 T8/T16/T32 为 16060/19332/19637 MiB/s；总
    sys CPU 约 1.8–2.7 s。T32 16 MiB 回落可能与 16 逻辑 CPU 绑定下
    32 worker 竞争有关。
  - sparse `pwrite` 约 2.20–2.31 GiB/s，与预分配相近；setup 4 GiB
    `fallocate` 约 0.7 ms、`ftruncate` 约 0.2 ms；每项测试末尾 4 GiB
    `fdatasync` 约 1.05–1.07 s。mmap `memcpy`（prealloc/sparse）
    约 3.0–3.8 GiB/s，`MAP_POPULATE` 约 5.0–7.5 GiB/s，均低于独立文件
    pwrite，不重新采用。
  - 判断：NVMe/XFS 上同 inode 并发 `pwrite` 争用明确复现（不是 tmpfs
    特有）；qsync 的 P8→P16 平台和接收端 sys CPU 增长与该结论一致。
- **`fdatasync`/预分配微基准**：1 GiB 预分配文件按 16 MiB 分块
  `pwrite`+`fdatasync`：wall 0.713 s（1436.3 MiB/s），单次 `fdatasync`
  中位 4.05 ms（min 3.88/max 7.58），累计 0.286 s；一次性写 1 GiB
  `pwrite` 0.204 s + 末尾 `fdatasync` 0.249 s，共 0.453 s（2259.7 MiB/s）。
  8 GiB `fallocate` 约 0.07 ms，文件/目录 fsync 约 0.13/0.014 ms。
  XFS 上预分配近零成本，16 MiB 粒度串行 `fdatasync` 有可测成本
  （约 4 ms/次）；默认 checkpoint 未变，commit 流水线在本次真实传输中
  启用且不变量通过，未做调参。
- **kill -9 续传与提交不变量**：8 GiB P1 传输到 26.7% 时 `kill -9`
  server（客户端 rc=4），`.qsync.part`（8 GiB）和 `.qsync.meta`（16568 B）
  保留；重跑续传 151 chunks，新发送 6056574976 bytes（4.856 s，
  1189.4 MiB/s），大小与 SHA-256 一致，sidecar 清理干净。覆盖真实
  NVMe 上的持久化 checkpoint 恢复与最终 rename/清理；ACK 前
  `fdatasync → bitmap/hash → meta` 顺序与 commit 流水线由现有单测覆盖。
- **结论**：常规磁盘/NVMe 最小验证完成。NVMe/XFS 复现同 inode 并发
  `pwrite` 争用，且 `pwrite` 产品路径的正确性、续传和提交不变量通过；
  保留预分配，不采用 mmap，不调整默认值或产品代码。减少同 inode 并发写/
  合并写的通用方案现有 NVMe 证据支持，但尚未实现或立项；单机 NVMe
  RAID0/XFS 结果不能替代 50GE 网络或存储到存储矩阵，环境专项仍按 §8 与
  roadmap §10.5 暂不启动。
- **对后续 qsync 的帮助**：
  1. **明确写路径优化的优先级与上限**：同文件 `pwrite` 在 NVMe 上
     T1–T32 停在约 2.2 GiB/s（T1 已约 2.25 GiB/s），独立文件可达
     14.5–19.6 GiB/s；qsync P8 为 1847.0 MiB/s、P16 为 1774.9 MiB/s，
     接收端 sys CPU 从 6.67 s 升到 65.11 s，user CPU 基本不变，P16 平均
     约 14.4 核（绑定 48 逻辑 CPU），未受 CPU 饱和限制。仅靠增减同 inode
     并发度未必能突破该平台（单纯串行化也受 T1 约 2.25 GiB/s 限制）；后续
     若优化写路径，需评估写合并、分片暂存后合并等方案的收益及额外拷贝
     成本，同时保持 ACK 前持久化顺序和内存有界。
  2. **为 commit/`fdatasync` 流水线提供实盘基线**：16 MiB 粒度
     `fdatasync` 中位约 4.05 ms/次；XFS 上 `fallocate` 近零开销，sparse
     与预分配接近。后续评估 checkpoint 或 commit 流水线改动可直接对比；
     当前 commit 流水线在真实 NVMe 上不变量通过，但单机单次数据不足以
     调整默认 checkpoint。
  3. **排除不适合的方向**：NVMe 上 mmap 仍有 3.0–3.8 GiB/s（`MAP_POPULATE`
     5.0–7.5 GiB/s），低于独立文件 `pwrite`，维持移除 mmap；XFS 上预分配
     开销可忽略，继续保留预分配，不引入 sparse 或 tmpfs 专用门控。
  4. **建立可复用的正确性回归基线**：8 GiB 传输、size/SHA-256、kill -9
     后 151 chunks 续传、无 sidecar 残留及 `cargo test --workspace` 全部
     通过；后续修改接收端写路径或提交路径时可直接复用同一组检查，避免
     破坏 ACK 前持久化和续传语义。
  5. **边界与使用方式**：结果只代表单机 loopback、2×NVMe RAID0 + XFS、
     单次最小验证，不能直接推导 50GE 网络或存储到存储性能，也不代表
     单裸盘/ext4。后续若做候选写路径 A/B，可在同类 NVMe 节点上按
     P1/P4/P8/P16 和独立文件 shard 基线对比；是否进入优化需另行立项。

### 7.7 接收端写路径 Phase 0 微基准（2026-12-22）

- **范围与边界**：在独立 NVMe 节点（2×NVMe RAID0 + XFS，reflink=1）
  执行 Phase 0 机制/合并微基准；同节点 ext4、tmpfs 仅作 O_DIRECT/
  合并兼容性对照。4 GiB 写微基准绑定 NVMe NUMA 的 16 个逻辑 CPU，
  单线程 `fdatasync`/合并绑定 1 个逻辑 CPU；每项 2 次重复（除标注
  64/32 次 checkpoint 的 sync 统计），写帧为 1 MiB（除非标注 chunk
  大小）。不改产品代码、协议、meta 布局或默认值；raw 在
  `experiments/results/m9-write-path-phase0-20261222/`（含 C 微基准源和
  runner）。首次队列中 tmpfs 步骤因临时父目录被清理而失败，修正后由
  `run_tmpfs_fix.sh` 重跑 `fail=0`，有效 tmpfs 结果取重跑文件。
- **同 inode O_DIRECT 与独立文件对照**（4 GiB 预分配，1 MiB 帧写，
  write 阶段不含末尾 `fdatasync`；MiB/s 为 2 reps 均值，范围见 raw）：

| T | 同文件 buffered | 同文件 `O_DIRECT` | 独立文件 buffered | 独立文件 `O_DIRECT` | 同文件 buffered sys s | 同文件 `O_DIRECT` sys s |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 2312.7 | 7058.5 | 2315.9 | 7320.4 | 1.76 | 0.25 |
| 4 | 2263.0 | 6942.6 | 8608.8 | 6964.1 | 7.13 | 0.26 |
| 8 | 2270.2 | 6860.1 | 15933.9 | 6801.9 | 14.09 | 0.26 |
| 16 | 2212.1 | 7144.0 | 19401.1 | 6996.0 | 25.73 | 0.29 |

  - 同 inode `O_DIRECT` 在 T1–T16 稳定约 6.7–7.2 GiB/s，与独立文件
    `O_DIRECT` 的约 6.6–7.2 GiB/s 同一水平（约 7 GiB/s 为该节点直写
    上限），不再复现 buffered 同 inode 的约 2.2 GiB/s 平台；sys CPU
    由 T16 的 25.73 s 降至 0.29 s，user CPU 可忽略。
  - 同文件 `O_DIRECT` 末尾对整文件 4 GiB `fdatasync` 中位约 0.08–0.13 ms
    （总 <0.001 s），buffered 约 1.05 s；`O_DIRECT` 写入已完成数据
    传输，`fdatasync` 仍需保留以刷新设备/元数据，不能省略 ACK 前同步。
- **尾块对齐与 FS 支持探测**（64 MiB 文件 + 4 MiB+12345 尾测试）：
  - XFS/ext4：`O_DIRECT` open/1 MiB 对齐写/`fdatasync` 均成功（单次完整
    写后 `fdatasync` 约 0.056/0.069 ms），读回抽样校验通过。
  - 非 4K 对齐的尾块长度 12345 直接 `O_DIRECT` `pwrite` 返回
    `EINVAL`（errno 22）；两条回退均成功且校验通过：(a) 对齐前缀
    `O_DIRECT` 后末尾改用 buffered fd 写并 `fdatasync`（XFS/ext4 均成功）；
    (b) 末尾零填充到 16384 B 对齐 `O_DIRECT` 写，再 `ftruncate` 到精确
    文件长度并 `fdatasync`（最终 size=4206649，校验通过）。
  - tmpfs：`open(O_DIRECT)` 返回 `EINVAL`（errno 22），无直接 I/O 路径；
    需要回退到现有 C0 buffered 路径（tmpfs 上 C0 行为不变）。
- **16 MiB 粒度 `pwrite`+`fdatasync` 对照**（1 GiB 预分配，64 次/rep，
  每次 16 MiB = 16×1 MiB 帧，随后 `fdatasync`；2 reps）：

| FS | 模式 | write MiB/s | `fdatasync` 中位 ms | sync 总 s | 含 sync 总 MiB/s |
|---|---|---:|---:|---:|---:|
| XFS | buffered | 2329 / 2349 | 4.031 / 4.022 | 0.260 / 0.259 | 1464 / 1474 |
| XFS | `O_DIRECT` | 7347 / 7132 | 0.048 / 0.038 | 0.003 / 0.003 | 7186 / 7001 |
| ext4 | buffered | 1724 / 1718 | 6.026 / 5.969 | 0.389 / 0.386 | 1041 / 1043 |
| ext4 | `O_DIRECT` | 3631 / 3572 | 0.134 / 0.130 | 0.009 / 0.009 | 3517 / 3466 |

  - 与 §7.6 的 16 MiB `fdatasync` 中位约 4.05 ms 一致；直接 I/O 下单次
    checkpoint 同步开销降至约 1/80–1/45，且 ext4 同样受益（T1 总吞吐
    约 3.5 GiB/s vs buffered 约 1.0 GiB/s）；verify 抽样均通过。
- **分片映射、写入与提交**：
  - 映射校验：`shard=chunk_id%S`、`slot=chunk_id/S`、
    `offset=slot*chunk_size` 在 4 GiB（256 chunks）S=4/8 与
    48 MiB+12345（4 chunks）S=4/8 上全部 `ok=1`；尾文件在 S=8 时允许
    空分片，分片长度总和等于文件长度。
  - 4 GiB 分片 buffered 写入（S=4/8，frame=每 1 MiB 锁/per-chunk=每
    16 MiB 锁，P1/4/8/16；MiB/s 为 2 reps 均值；锁等待为 per-lock
    平均 / 单线程累计最大）：

| S | 锁 | P1 | P4 | P8 | P16 | P16 锁等待 avg / 最大 ms |
|---:|---|---:|---:|---:|---:|---|
| 4 | frame | 2309.8 | 8567.5 | 8573.5 | 8519.1 | 1.363 / 439.5 |
| 4 | chunk | 2301.2 | 8515.5 | 8516.7 | 8543.8 | 21.608 / 465.3 |
| 8 | frame | 2321.3 | 8559.0 | 16013.7 | 15907.3 | 0.486 / 184.9 |
| 8 | chunk | 2306.2 | 8597.1 | 15869.7 | 15436.0 | 7.864 / 188.7 |

    所有分片 verify 抽样通过；末尾分片 `fdatasync` 总耗时约
    1.04–1.06 s（4 GiB，未计入写入 wall）。S=4 在 P8/P16 被 4 个
    inode 限制在约 8.5 GiB/s，S=8 可达约 15.6 GiB/s（P16 锁等待上升）；
    frame 与 chunk 锁吞吐接近，但锁等待统计和粒度不同。
  - checkpoint `fdatasync`（8 个预分配分片，顺序同步 touched 分片；
    `spread16`: 每 checkpoint 共 16 MiB 摊到 K 个分片；`per_shard16`:
    每个 touched 分片各 16 MiB；64/32 次重复）：

| 模式 | K | 每分片 MiB | checkpoint 中位 ms | checkpoint p95 ms | 单次调用中位 ms | sync 总 s | 对应数据量 MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| spread16 | 1 | 16 | 4.083 | 4.185 | 4.083 | 0.262 | 1024 |
| spread16 | 4 | 4 | 4.312 | 4.403 | 1.081 | 0.277 | 1024 |
| spread16 | 8 | 2 | 4.527 | 4.566 | 0.571 | 0.290 | 1024 |
| per_shard16 | 1 | 16 | 4.054 | 4.137 | 4.054 | 0.130 | 512 |
| per_shard16 | 4 | 16 | 16.694 | 17.034 | 4.184 | 0.534 | 2048 |
| per_shard16 | 8 | 16 | 33.351 | 34.172 | 4.161 | 1.072 | 4096 |

    顺序同步 1/4/8 个分片时，即使把 16 MiB 摊到多个分片，checkpoint
    同步中位仍约 4.1–4.5 ms；每分片各 16 MiB 时同步时间随分片数近似
    线性（约 4.1–4.2 ms/分片），同步吞吐约 3.5–3.9 GiB/s，明显低于
    分片 buffered 写入的约 8.3–15.6 GiB/s。分片模型若不解决 commit
    `fdatasync` 开销，端到端仍会受约 3.5–3.9 GiB/s 的同步上限约束。
- **最终合并**（XFS 8 GiB，S=8，512 个 16 MiB chunk；`reflink`/
  `copy_file_range`/`plain`/`auto`，单线程；拷贝阶段与 fsync 分开计）：

| 方法 | copy s | fsync s | total s | 含 sync MiB/s | free 增量 | 校验 |
|---|---:|---:|---:|---:|---:|---|
| reflink | 0.0058 | 0.0002 | 0.0060 | 1363154 | 12288 B | 1 |
| copy_file_range | 0.0134 | 0.0007 | 0.0141 | 579579 | 12288 B | 1 |
| plain | 4.3735 | 2.0413 | 6.4148 | 1277 | 8589934592 B | 1 |
| auto | 0.0059 | 0.0002 | 0.0061 | 1347847 | 12288 B | 1 |

    XFS 上 `FICLONERANGE` 与 `copy_file_range` 均为元数据级近零空间
    开销（额外约 12 KiB），`plain` 1 MiB 缓冲拷贝总耗时 6.4 s、额外
    空间 8 GiB；`auto` 选择 reflink（表内含 sync MiB/s 为元数据级操作，
    不代表实际数据拷贝带宽）。XFS 尾块（48 MiB+12345，S=4）上
    reflink/copy_file_range/plain/auto 均成功且校验通过（XFS 接受该
    非对齐尾范围 reflink，额外空间为 0/0/约 48 MiB/0）。
  - ext4 与 tmpfs（同节点 128 MiB，S=8）：
    - `reflink` 两者均失败 `EOPNOTSUPP`（errno 95）；`auto` 正确回退到
      `copy_file_range`（reflink_chunks=0，cfr_chunks=8，errno 记录 95），
      校验通过。
    - `copy_file_range` 成功：ext4 total 0.1398 s（915.6 MiB/s，额外
      空间约 128 MiB）；tmpfs total 0.0301 s（4250.1 MiB/s，额外空间
      约 128 MiB）。
    - `plain` 成功：ext4 0.1481 s（864.2 MiB/s），tmpfs 0.0416 s
      （3076.7 MiB/s），额外空间均约 128 MiB；`auto` 未触发 plain
      分支（因为两 FS 的 `copy_file_range` 都成功），但 standalone
      plain 回退已验证。所有成功路径抽样校验通过。
- **Phase 0 判定**：
  - **C2 通过机制门槛，优先进入 Phase 1 原型**：同 inode `O_DIRECT`
    在 T1–T16 达到约 6.7–7.0 GiB/s，与独立文件 direct 的约
    6.6–7.2 GiB/s 同一水平（直写物理上限），不再受同 inode buffered
    `pwrite` 约 2.2 GiB/s 平台限制；sys CPU 从 T16 25.73 s 降到
    0.29 s；16 MiB checkpoint `fdatasync` 中位 0.04 ms（XFS）/0.13 ms
    （ext4）。尾块可用 buffered 回退或对齐填充+`ftruncate`；ext4 支持
    直接 I/O；tmpfs 不支持 `open(O_DIRECT)`，需要保留 C0 buffered
    回退。原型仍需解决固定对齐缓冲、尾块策略、以及不支持/慢盘环境的
    回退或显式选项，不能直接改默认值。
  - **C3 保留为回退候选，不作为首选**：分片 buffered 写入可达约
    8.3–15.6 GiB/s，XFS 上 reflink/`copy_file_range` 合并几乎零成本且
    无额外空间；但顺序 `fdatasync` 在 1/4/8 分片下仍约 0.26–1.07 s
    总耗时、同步吞吐约 3.5–3.9 GiB/s，ext4/tmpfs 无 reflink 时合并
    需要真实拷贝和约 2× 临时空间。若 C2 因慢盘兼容/默认策略不能落地，
    再基于该证据评估 C3 原型。
  - 未修改产品代码、协议、meta、默认值或现有测试；Phase 1 待评审
    启动。

### 7.8 接收端 C1 单写者/写合并 50GE tmpfs A/B（2026-12-23）

- **目的与范围**：验证 2026-12-22 实现的 C1 单写者/写合并原型（仅
  `QSYNC_WRITE_MODE=c1` 启用，默认仍 buffered）在 50GE tmpfs 上相对
  当前默认 buffered `pwrite` 的表现。tmpfs 不支持 `O_DIRECT`，本实验
  只测 C1 buffered 路径，不涉及 C2/NVMe；不改产品默认值。
- **方法**：使用同一静态 musl 二进制（HEAD `d1066f4`，qsync 0.3.0，
  SHA-256 `08cadbca7fe6240d0161b9162493b33a0299d2ad49634f1130013fd71668c06a`），
  两臂仅 wrapper 不同：`buffered` 清空 `QSYNC_WRITE_MODE`，`c1` 设置
  `QSYNC_WRITE_MODE=c1`；已确认持久 server 继承该环境变量。32 GiB
  非周期随机数据，源/目标 tmpfs，`server_mode=persistent`、常驻单
  server `both`、数据面 TCP+BBR；FWD P4/P8/P16/P32 + REV P8，各
  warmup 1 + measured 3，run1 校验 SHA-256；测试期 bond
  `xmit_hash_policy=layer3+4`，结束后恢复 `layer2`，进程绑定 16 CPU。
  两臂串行执行：buffered 00:31:09–00:46:17 UTC，c1
  00:46:17–01:01:53 UTC。raw 见
  `experiments/results/m9-hb-50ge-c1-20261223/`。
- **结果**（measured 中位数；wall 为端到端秒，CPU 为接收端 user/sys
  秒）：

| case | buffered MiB/s | c1 MiB/s | 变化 | buffered wall | c1 wall | buffered recv user/sys | c1 recv user/sys |
|---|---:|---:|---:|---:|---:|---:|---:|
| FWD P4 | 3327.8 | 1852.6 | -44.3% | 17.78 | 25.42 | 10.77 / 36.43 | 16.94 / 58.65 |
| FWD P8 | 3212.2 | 1712.0 | -46.7% | 18.00 | 27.07 | 11.01 / 67.31 | 17.20 / 64.41 |
| FWD P16 | 2928.4 | 1640.9 | -44.0% | 19.16 | 27.79 | 11.02 / 100.22 | 17.85 / 66.21 |
| FWD P32 | 2597.7 | 1592.1 | -38.7% | 20.35 | 28.39 | 10.47 / 118.95 | 18.56 / 66.63 |
| REV P8 | 2362.4 | 1259.1 | -46.7% | 24.18 | 36.28 | 11.52 / 98.33 | 20.67 / 78.55 |

  - 两臂各 15/15 measured + 5 warmup 全部 `rc=0`、`size_ok=true`，run1
    SHA-256 全部通过；两臂测试期发送端最忙 slave 占比中位均为
    50.0%–50.8%，非 LAG 偏斜。
  - C1 在所有测点回退 38.7%–46.7%，正向吞吐仅 1592–1853 MiB/s 且随
    并行度略降；buffered 正向为 2598–3328 MiB/s。
  - 接收端 P16/P32 sys CPU 由 100.2/119.0 s 降至 66.2/66.6 s，说明并发
    `pwrite` 争用下降；但 user CPU 由 10.5–11.5 s 升至 16.9–20.7 s，
    接收端 RSS HWM 由约 40,568 KiB 升至 175,148 KiB（FWD），wall
    增加约 7.6–12.1 s。推测单写者串行化及额外复制/队列开销成为更严重
    瓶颈（未做逐项 profiling），收益不足以抵消。
- **结论**：C1 在 50GE tmpfs 上为明确负结果，不进入默认路径、不优先
  继续调优，保留 opt-in 原型；该结果只代表 tmpfs 上的 C1 buffered
  路径，不代表 NVMe 或 C2；下一步优先实现 C2 同 inode 对齐 `O_DIRECT`
  原型。

### 7.9 接收端 C2 同 inode 对齐 O_DIRECT 原型 NVMe A/B 与 50GE tmpfs 回退回归（2026-12-23）

- **目的与范围**：验证 2026-12-23 实现的 C2 同 inode 对齐直接 I/O 原型
  （`ReceiverWriteMode::Direct`，仅 server 原型环境变量
  `QSYNC_WRITE_MODE=c2` 启用，默认仍 `Buffered`）在真实 NVMe 上的收益、
  正确性和回退。NVMe 为单机 loopback（TCP），不涉及 50GE 存储到存储；
  50GE tmpfs 小矩阵只验证 `O_DIRECT` 不可用时自动回退 C0 及相对
  buffered 无退化。
- **原型实现**：
  - `ReceiverWriteMode::Direct` 仅在 `parallel > 1`、多 chunk 且传输
    未完成时启用；保留原 buffered fd，并对同一预分配 `.part` 另开
    `O_DIRECT` fd。每个 worker 持有 1 MiB、4096 对齐的固定缓冲，复制
    帧 payload 后，仅当 offset 和长度都 4096 对齐时直接写，否则（含末尾
    非对齐尾块）走 buffered fd。固定额外内存
    `direct_io_overhead(parallel) = parallel × 1 MiB` 计入 server 的
    `MemoryBudget`。
  - `open` 返回 `EINVAL`/`EOPNOTSUPP`/`ENOSYS` 时回退 C0；运行中首个
    direct 写返回这些错误时置降级标志并用 buffered fd 重试当前帧。
    协议、`.part`/`.meta` 布局、`fdatasync → bitmap/meta → ACK_COMMIT`
    顺序和 `finish`/续传语义均未变。
  - `cargo fmt --all -- --check`、workspace clippy `-D warnings` 和
    `cargo test --workspace`（215 个测试）通过；新增/扩展单测覆盖对齐
    缓冲与对齐判定、unsupported 错误分类、Direct loopback 多连接/多
    chunk/非对齐尾块、重复 chunk 幂等、续传和 tmpfs 回退。
- **NVMe 方法**：同一静态 musl 二进制（qsync 0.3.0，工作区 C2 原型，
  SHA-256 `d3fc59a3a46eee9664c6d4fcedb4980c1e3792e07165e35ec3c80cfa0366c189`），
  两臂仅 wrapper 不同：`buffered` 清空 `QSYNC_WRITE_MODE`，`c2` 设置
  `QSYNC_WRITE_MODE=c2`；已确认持久 server 继承该环境变量。源为 8 GiB
  非周期随机 tmpfs 数据；目标分别为 NVMe/XFS（2×NVMe RAID0，
  `reflink=1`）与同节点 NVMe/ext4（2×NVMe RAID1）；sender/server 绑定
  NVMe 所在 NUMA 的 48 个逻辑 CPU，常驻 server TCP loopback，默认
  16 MiB chunk/checkpoint。XFS 跑 P1/P4/P8/P16，ext4 跑 P4/P8/P16，各
  warmup 1 + measured 3，run1 校验 SHA-256；C2 P4/P8 warmup 通过
  `/proc/<pid>/fdinfo` 确认 `.part` 同时存在 buffered 与 `O_DIRECT`
  fd（`O_DIRECT` 标志位存在；C0 无 direct fd）。
- **XFS 结果**（measured 中位数；wall 为端到端秒，recv user/sys 为接收
  端秒）：

| case | C0 MiB/s | C2 MiB/s | 变化 | C0 wall | C2 wall | C0 recv user/sys | C2 recv user/sys |
|---|---:|---:|---:|---:|---:|---:|---:|
| P1 | 1147.2 | 1150.6 | +0.3% | 7.226 | 7.224 | 1.74 / 6.79 | 1.69 / 6.83 |
| P4 | 1703.8 | 6418.0 | +276.7% | 4.922 | 1.367 | 1.95 / 15.20 | 2.03 / 1.36 |
| P8 | 1822.4 | 6962.7 | +282.0% | 4.622 | 1.267 | 1.75 / 33.55 | 2.25 / 2.14 |
| P16 | 1748.6 | 6846.5 | +291.5% | 4.771 | 1.317 | 1.78 / 67.60 | 2.20 / 2.26 |

  - XFS 共 8 warmup + 24 measured，全部 `rc=0`、`size_ok=true`、无
    sidecar；8 个 measured run1 SHA-256 全部通过。P1 作为对照基本不变
    （C2 在 P1 保持 C0）；C2 P4/P8/P16 为 6418–6963 MiB/s，且 wall
    由 4.6–4.9 s 降至 1.27–1.37 s。
  - 接收端 sys CPU P4/P8/P16 由 15.20/33.55/67.60 s 降至
    1.36/2.14/2.26 s，user CPU 略升；server RSS HWM 由
    5620/9152/18900 KiB 升至 9048/14008/33488 KiB（P16 约增加 14.2 MiB，
    与 16 MiB 对齐缓冲相符）；client CPU/RSS 基本不变。
- **ext4 结果**（同一二进制、同一方法）：

| case | C0 MiB/s | C2 MiB/s | 变化 | C0 wall | C2 wall | C0 recv user/sys | C2 recv user/sys |
|---|---:|---:|---:|---:|---:|---:|---:|
| P4 | 1204.8 | 3365.3 | +179.3% | 6.932 | 2.570 | 1.84 / 25.10 | 2.04 / 2.47 |
| P8 | 1223.2 | 3353.1 | +174.1% | 6.833 | 2.569 | 1.80 / 51.63 | 2.00 / 2.51 |
| P16 | 1123.8 | 3350.4 | +198.1% | 7.426 | 2.571 | 1.76 / 102.68 | 2.47 / 3.51 |

  - ext4 共 6 warmup + 18 measured，全部 `rc=0`、`size_ok=true`、无
    sidecar；6 个 measured run1 SHA-256 全部通过；C2 warmup 同样观察到
    `O_DIRECT` fd。server RSS HWM P4/P8/P16 由
    6932/7468/20044 KiB 升至 10008/13228/30068 KiB。
  - ext4 C2 为 3350–3365 MiB/s，P4–P16 基本持平，明显低于 XFS 的
    6418–6963 MiB/s；具体文件系统/RAID 层原因未做进一步 profiling，
    结论仅限本节点与配置。
- **kill -9 续传与不变量**：
  - XFS C2 P8 在 `meta` 已出现提交更新后 `kill -9` server：sender
    rc=4（wall 0.304 s），`.part`（8 GiB）和 `.meta`（16568 B）保留；
    重启同模式 server 续传，跳过已提交 112 chunks（resumed=112），重发
    400 chunks、6710886400 bytes，用时 0.955 s（6701.4 MiB/s），wall
    1.029 s；size/SHA 通过、无 sidecar、direct fd 仍生效。
  - ext4 C2 P8 同样 `kill -9`：sender rc=4（0.333 s），`.part`/`.meta`
    保留；续传跳过已提交 59 chunks（resumed=59），重发 453 chunks、
    7600078848 bytes，用时 2.132 s（3400.1 MiB/s），wall 2.206 s；
    size/SHA 通过、无 sidecar、direct fd 仍生效。
  - 既有 `cargo test --workspace` 覆盖 `fdatasync → bitmap/hash → meta →
    ACK_COMMIT`、重复 chunk 幂等和崩溃恢复语义，全部通过。
- **50GE tmpfs 回退回归**：8 GiB tmpfs、常驻 server `both`、TCP+BBR，
  `buffered`/`c2` 两臂，FWD P4/P8/P16 + REV P8，warmup 1 + measured 3，
  run1 SHA-256；bond 测试期 `layer3+4`，结束后恢复 `layer2`。tmpfs
  不支持 `O_DIRECT`，C2 `open` 返回 `EINVAL` 后自动回退 C0。

| case | buffered MiB/s | c2 MiB/s | 变化 |
|---|---:|---:|---:|
| FWD P4 | 3153.8 | 3178.6 | +0.8% |
| FWD P8 | 3163.6 | 3201.1 | +1.2% |
| FWD P16 | 2911.9 | 2902.2 | -0.3% |
| REV P8 | 2193.8 | 2188.7 | -0.2% |

  - 两臂各 4 warmup + 12 measured 全部 `rc=0`、`size_ok=true`、无
    sidecar；run1 SHA-256 全部通过；差异在 ±1.2% 噪声内，无可见回退。
- **结论**：C2 原型在 NVMe/XFS 和 NVMe/ext4 上均显著提升接收端吞吐并
  降低并发 buffered `pwrite` 的 sys CPU；P1 保持不变；tmpfs 自动回退
  C0 与 buffered 无可见退化；XFS/ext4 的 `kill -9` 续传、SHA、无 sidecar
  和 direct fd 生效均验证通过。当前仅作为 opt-in 原型保留
  （`QSYNC_WRITE_MODE=c2`），默认仍 `Buffered`，未修改协议、meta 或
  默认值；默认化、慢盘/网络文件系统上 `O_DIRECT` 的兼容策略以及 C1/C3
  去留待决策（2026-12-25 已产品化为 `--write-mode direct`、移除 C1 并
  不启动 C3，见 §7.19）。raw 见
  `experiments/results/m9-nvme-c2-20261223/`、
  `experiments/results/m9-nvme-c2-ext4-20261223/` 和
  `experiments/results/m9-hb-50ge-c2-regress-20261223/`。

### 7.10 50GE WAN 仿真基线与 6 条件诊断（2026-12-24）

- **目的**：在 qsync 产品路径 50GE WAN 烟测前，确认 netem/GSO 仿真可用性、
  发送端 leaf qdisc、B 端 PHY 丢包和 6 个目标条件，并量化环境限制。
  本阶段只使用 UDP GSO 诊断收发器（源端口均衡 + UDP GRO），不是 qsync。
- **方法**：50GE 两节点 2×25G `bond0`，测试期 `layer3+4`、结束恢复
  `layer2`；P32，目标 payload 约 47Gbps（约 48.4Gbps wire），发送 8s/
  接收 14s，进程绑定 CPU 32–47；netem 挂 A 端 `bond0` egress：
  `delay + loss + limit 1000000 + rate 50gbit`（无 rate 对照除外）。
  发送端 slave 叶子 qdisc 可临时在 `fq_codel` 默认、`aqmoff`
  （`target=50ms`/`interval=500ms`）和 `pfifo` 间切换，结束恢复默认；
  B 端 ring 保持 1024，仅在对照试例临时改 8192。raw 见
  `experiments/results/m9-hb-50ge-wan-sim-20261224/`。
- **leaf/PHY 诊断**：
  - 默认 `fq_codel` leaf 在 `delay 100ms + loss 0.01% + rate 50gbit`
    下仍有 A 端 AQM 丢弃 90 skb（约 4140 分段）；`aqmoff` 和 `pfifo`
    叶子丢弃均为 0，接收端侧账目分别闭合到 B PHY 丢弃。
  - 无 netem baseline 中 B 端 ring 8192 造成 5.8062% 丢包
    （PHY 丢弃 1,949,268 帧、pause 29684），恢复 1024 后为
    0/0/164 帧；ring 保持默认 1024。
  - 预热必要：冷启动首轮 baseline 为 4311–71717 帧 PHY 丢弃
    （0.037%–0.214%）；预热后无 netem baseline 为 0/0/164 帧。
  - 稳定试例中 B 端仍有约 633–6396 帧（随条件/时序波动）的
    `rx_discards_phy`，主机侧 `rx_drop`、`rx_out_of_buffer`、UDP
    `RcvbufErrors` 均为 0，与 `rx_buffer_passed_thres_phy`、pause 帧
    相关；归因于该 NIC 接收突发底噪，不作为 qsync 问题或继续做环境
    专项调参。
- **6 条件仿真基线**：固定 `pfifo` leaf、ring 1024，1 轮预热 + 两轮
  `100/200ms × 0.01%/0.1%/1%`（每轮含 `rate 50gbit`），共 13/13
  成功；结果如下（总丢包为发送分段减接收分段，PHY 为 B 端
  `rx_discards_phy` 帧数）：

| 条件 | 总丢包 r1 / r2 | netem drop skb r1/r2 | B PHY r1/r2 | 接收 Gbps r1/r2 | max gap |
|---|---:|---:|---:|---:|---:|
| 100ms, 0.01% | 0.0224% / 0.0224% | 74 / 79 | 4113 / 3887 | 46.990 / 46.990 | 46 |
| 100ms, 0.1% | 0.1011% / 0.1005% | 704 / 708 | 1552 / 1180 | 46.953 / 46.953 | 92 / 46 |
| 100ms, 1% | 0.9867% / 1.0320% | 7167 / 7510 | 1758 / 1059 | 46.537 / 46.516 | 138 |
| 200ms, 0.01% | 0.0159% / 0.0197% | 79 / 67 | 1714 / 3522 | 46.993 / 46.991 | 46 |
| 200ms, 0.1% | 0.1137% / 0.1094% | 778 / 746 | 2490 / 2397 | 46.947 / 46.949 | 92 |
| 200ms, 1% | 0.9913% / 1.0002% | 7171 / 7169 | 2963 / 6094 | 46.535 / 46.531 | 138 / 92 |

  - 丢包账目：`总丢失 ≈ netem drop skb × 46 + A leaf drop × 46 + B PHY`，
    A leaf drop 全部为 0，残差 0 到 -184 分段（≤4 个 GSO skb）；预热
    试例总丢包 0.0629%（PHY 17775），不计入正式条件。
  - 0.01% 条件受 B PHY 底噪影响最大，总丢包约 0.0159%–0.0224%；
    0.1% 条件约 0.1005%–0.1137%；1% 条件约 0.9867%–1.0320%。所有
    条件主机侧 `rx_drop`、`rx_out_of_buffer`、B UDP 错误为 0。
  - GSO 粒度：netem 按约 64KB GSO skb（46×1400B 分段）丢包，max gap
    随注入丢包率为 46/92/138（1–3 个 GSO skb），不是逐 MTU 独立丢包。
- **结论**：50GE WAN 仿真 6 条件诊断基线可用，`pfifo` leaf + ring 1024 +
  预热作为固定配置；结果必须在报告中标注 B 端 PHY 环境底噪和 netem
  GSO 粒度。属于具体环境问题，不继续做 NIC 专项调参。下一步做 qsync
  产品路径的 50GE WAN 烟测（先 TCP/`auto` 默认参数、单个条件），正式
  WAN 矩阵仍未启动，目前没有 50GE WAN qsync 性能结论。raw 见
  `experiments/results/m9-hb-50ge-wan-sim-20261224/`。

### 7.11 50GE WAN qsync 产品路径烟测（2026-12-24）

- **目的**：验证 50GE WAN 仿真固定配置下 qsync 产品路径（常驻 `both`
  server、`--protocol auto`、TCP 默认 `parallel=8`）的连通性、数据正确性、
  qdisc/bond 恢复和 32 GiB 默认参数基线，为正式矩阵做准备。
- **方法**：静态 musl qsync 0.3.0（SHA-256 `d3fc59a3...6c189`，两端
  一致）；A→B 正向，`delay 100ms`、`loss 0.01%`、`rate 50gbit`、
  `limit 1000000`，测试期 `xmit_hash_policy=layer3+4`，A 端 slave 叶子
  临时使用 `pfifo limit 1000000`，ring 保持 1024，进程绑定 CPU 32–47；
  未设置 `QSYNC_WRITE_MODE`（默认 buffered）。先跑 1 GiB 功能烟测，
  通过后跑 32 GiB（无额外独立 warm-up）。raw 见
  `experiments/results/m9-hb-50ge-wan-smoke-20261224/`。
- **结果**：

| 用例 | 大小 | selected | wall | 吞吐 | rc / size / SHA | CPU（发送/接收） | RSS（发送/接收） |
|---|---:|---|---:|---:|---|---|---:|
| HB50-WAN-SMOKE-1G | 1024 MiB | Tcp+BBR | 7.689 s | 181.0 MiB/s | 0 / true / true | 12.7% / 16.7% | 10.8 / 12.2 MiB |
| HB50-WAN-SMOKE-32G | 32768 MiB | Tcp+BBR | 168.472 s | 205.7 MiB/s | 0 / true / true | 15.8% / 25.4% | 10.9 / 12.9 MiB |

  - 1 GiB：sender/recv UDP 错误、`rx_drop`、`tx_drop` 均为 0。
  - 32 GiB：两 slave 发送量 `17.946/17.982 GB`（约 50/50），`rx_drop`/
    `tx_drop` 为 0；接收端出现 `udp_in_datagrams=743`、
    `udp_rcvbuf_errors=33`（TCP 路径不受影响，作为观察项记录）。
  - 测试后 `overall.log` 记录 leaf qdisc 恢复默认 `mq/fq_codel`（rc=0），
    两端 bond `xmit_hash_policy` 恢复 `layer2`，ring 保持 1024，无残留
    qsync 进程；烟测自建 `/dev/shm` 目录已清理。
- **结论**：50GE WAN 仿真下 qsync 产品路径功能与 32 GiB 默认参数基线
  通过，`auto` 在可用 BBR 的新内核发送端选择 TCP+BBR。随后启动
  `experiments/configs/m9-hb-50ge-wan.json` 定义的正式前向矩阵（6 条件 ×
  `tcp`/`quic`/`auto` × warmup 1 + measured 3，32 GiB，固定 `pfifo`
  leaf、ring 1024、`limit 1000000`）；该矩阵于 2026-12-24T04:25Z 按计划
  中止，完成 18/18 warmup 和 20/54 measured，保留 partial raw 并转入
  单轮优化探索（§7.12）。runner 新增可选 `netem_limit` 配置项（默认仍
  100000，不改变既有实验）。本阶段不修改产品代码或默认值。

### 7.12 50GE WAN 正式矩阵部分结果与单轮优化探索（2026-12-24）

- **目的**：不继续完整 3 轮正式矩阵，先用已有 run 1 数据定位瓶颈，再做
  少量单轮小实验确认可优化点；本阶段为探索性结果，不作为完整 50GE WAN
  正式结论。raw 见
  `experiments/results/m9-hb-50ge-wan-formal-partial-20261224/`、
  `...-opt1-20261224/`、`...-opt2-20261224/`。
- **正式矩阵部分结果**：`m9-hb-50ge-wan.json` 于 2026-12-24T00:59:54Z
  启动，原计划 18 warmup + 54 measured；04:25Z 按计划中止，完成 18/18
  warmup 和 20/54 measured，全部 `rc=0`、`size_ok=true`、`sha_ok=true`。
  run 1 六个条件（32 GiB，`parallel=8`，QUIC `connections=1`）如下，
  单位 MiB/s；`auto` 在可用 BBR 的新内核发送端均选 TCP+BBR：

  | 条件 | TCP | QUIC | `auto`（selected） |
  |---|---:|---:|---|
  | 100 ms / 0.01% | 205.1 | 253.5 | 206.0（Tcp） |
  | 100 ms / 0.1% | 190.7 | 194.2 | 190.6（Tcp） |
  | 100 ms / 1% | 131.0 | 149.7 | 132.3（Tcp） |
  | 200 ms / 0.01% | 97.3 | 129.9 | 97.3（Tcp） |
  | 200 ms / 0.1% | 86.6 | 100.2 | 86.7（Tcp） |
  | 200 ms / 1% | 57.5 | 74.4 | 57.2（Tcp） |

  run 2 仅完成 D100-P001 的 `tcp` 205.5、`quic` 255.5；中止时进行中的
  `auto` run 2 未写入结果行。
- **窗口瓶颈与基线判断**：各条件吞吐基本与有效在途窗口/RTT 成正比
  （100 ms/0.01%：TCP 约 20.5 MiB、QUIC 约 25.4 MiB）；CPU 仅约
  5–18%/7–27%，两 slave 发 tx_drop 为 0；与既有 10GE WAN 相同条件
  TCP 203.4/97.4 MiB/s 基本一致，说明瓶颈不是 50GE 链路/NIC，而是
  单连接窗口：节点默认 `tcp_wmem=4 MiB`、`tcp_rmem=6 MiB`，qsync
  未显式设置 TCP `SO_SNDBUF/SO_RCVBUF`（自动调优受上述上限约束）；
  QUIC 每连接窗口 32 MiB（与有效在途约 25 MiB 一致），且单 QUIC 连接
  全部走一个 bond slave。
- **单轮优化 round 1（100 ms / 0.01% / 50gbit，8 GiB，单次，无 warmup）**：
  固定 A→B、常驻 `both` server、`pfifo` leaf/ring 1024/CPU 32–47，
  沿用默认 sysctl 和产品二进制，结果（全部 `rc=0`/size/SHA 通过）：

  | 候选 | MiB/s | wall s | sender/recv CPU % | slave tx share |
  |---|---:|---:|---:|---|
  | TCP P16 | 398.0 | 25.132 | 32.9 / 41.8 | 50.0% / 50.0% |
  | TCP P32 | 772.9 | 17.128 | 55.0 / 65.7 | 46.9% / 53.1% |
  | QUIC N2, parallel=32 | 486.0 | 19.679 | 180.9 / 168.8 | 0.0% / 100.0% |
  | QUIC N4, parallel=32 | 777.7 | 13.519 | 360.4 / 279.1 | 23.8% / 76.2% |
  | QUIC N8, parallel=32 | 908.9 | 12.439 | 568.8 / 295.9 | 74.6% / 25.4% |

  观察：TCP P16/P32 相对默认 P8（205.1）为 1.94×/3.77×，接近线性；
  UDP rcvbuf/sndbuf 错误、rx/tx drop 均为 0；RSS 最高约 271 MiB。
  QUIC N2/N4/N8 相对 N1（253.5）为 1.92×/3.07×/3.59×，N4 后明显
  次线性；CPU 未饱和（N8 sender 约 5.69 核、recv 约 2.96 核），
  多连接在 bond 上分布偏斜（N2 全单 slave）。8 GiB 短跑中 QUIC N8
  进度速率仍持续上升（约 362→970 MiB/s），且 `wall_s` 含建连/收尾
  （TCP P32 传输段 10.599 s、wall 17.128 s），短跑可能低估稳态。
- **单轮优化 round 2（TCP socket buffer 归因诊断）**：同一 100 ms/
  0.01%/50gbit、8 GiB、复用 round 1 源文件；临时将 A/B
  `tcp_wmem`/`tcp_rmem` 最大值调为 32 MiB（结束后恢复）：

  | 候选 | MiB/s | wall s | sender/recv CPU % | slave tx share | 相对默认同 P |
  |---|---:|---:|---:|---|---:|
  | TCP P8 + BUF32 | 1058.3 | 11.425 | 80.3 / 88.2 | 49.8% / 50.2% | 5.16× |
  | TCP P16 + BUF32 | 1835.1 | 9.133 | 136.5 / 142.9 | 50.0% / 50.0% | 4.61× |

  两者 `rc=0`/size/SHA 通过，rx/tx drop 为 0，两 slave 约 50/50，
  RSS 10.7–20.8 MiB；P16 传输段 4.464 s、wall 9.133 s。提高 TCP
  自动调优上限显著解除吞吐限制（P8 205.1→1058.3、P16 398.0→1835.1），
  且 TCP P16+BUF32 快于 QUIC N8（908.9）且 CPU 低得多，确认默认 TCP
  socket buffer 上限是当前主要限制。
- **结论与下一步**：50GE WAN 仿真中，默认参数下吞吐受有效窗口/RTT
  限制而非 50GE 链路限制；提高 TCP 并行度或 socket buffer 均有效，
  QUIC 多连接可提高吞吐但存在次线性、CPU 和 bond 分布偏斜。下一步
  评估通用 TCP socket buffer 配置/受控显式设置的产品改动（不把测试机
  sysctl 写死为默认），并做小覆盖确认（100/200 ms × 0.01%，再抽测
  0.1%/1%）；QUIC 更长稳态和窗口可配置原型按后续结果决定。探索阶段
  未修改产品代码或默认值；后续实现见 §7.13。

### 7.13 通用 TCP socket buffer 选项实现（2026-12-24）

- **设计复盘与取舍**：§7.12 证明默认 OS TCP 自动调优上限会限制高 BDP
  路径吞吐；产品改动采用显式可选参数而非自动调参或默认开启，避免改变
  低延时/LAN 场景行为和把测试机 sysctl 写死：
  - `send` 和 `server` 新增 `--tcp-socket-buffer SIZE`；未设置时完全保持
    OS 自动调优，不调用 socket buffer setsockopt。
  - 显式指定时为每条 TCP 数据 socket 请求 `SO_SNDBUF`/`SO_RCVBUF`
    （每 socket 请求值，不是总预算）；发送端在建立 TCP 数据 stream 后
    配置；server 在发送 `ready` 前配置 TCP listener，Linux accepted
    socket 继承该设置，使接收窗口缩放按请求值协商。
  - 一次性 server 由 `send` 通过 `remote_command` 透传参数；常驻 server
    的接收侧由 `server --tcp-socket-buffer` 启动参数固定，`send
    --server-socket --tcp-socket-buffer` 配置发送侧；需要两端同时生效时
    分别指定。控制协议保持 v3 不变。
  - 内核可能翻倍或按 `net.core.rmem_max`/`wmem_max` 截断；helper 读取
    实际生效值，`--verbose` 记录，低于预期或 setsockopt 失败时记录告警
    并继续（不修改 sysctl）。仅影响 TCP 数据 socket，对 QUIC 无影响。
  - 该参数为显式内核 socket 缓冲请求，不按 `--memory-limit` 动态计算/
    不计入进程预算；文档说明每连接缓冲上限随 SIZE 和 `--parallel` 增长。
- **实现位置**：`crates/qsync/src/tcp.rs`（helper 与 listener 继承单测）、
  `cli.rs`（`SendArgs`/`ServerArgs` 字段与解析测试）、`client.rs`
  （TCP 数据 stream 配置与参数透传）、`server.rs`（listener 配置）、
  `persistent.rs`（`--start` 转发）、`ssh.rs`（远端命令构造与测试）、
  `tests/e2e/`（一次性与常驻模式带参传输）。
- **文档同步**：`docs/user-guide.md`、`docs/v0.1-implementation-spec.md`、
  `docs/persistent-server.md`、`docs/roadmap.md`、`AGENTS.md`、
  `docs/README.md` 已补充参数语义、内核上限/内存说明和常驻模式分工。
- **本地验证**：`cargo fmt --all -- --check`、workspace clippy
  （`-D warnings`）、workspace 测试 **218 项**全部通过（含新增 CLI 解析、
  socket buffer helper/listener 继承、remote command 和一次性/常驻 e2e），
  静态 musl release 构建通过；默认值、协议和 `auto` 策略未改变。
- **后续验证**：已用静态 musl 二进制在 50GE WAN 仿真完成 6 条件 8 GiB
  产品路径小覆盖（round 3/4，见 §7.14）；验证了不依赖测试机
  `tcp_wmem/tcp_rmem` 调整的实际收益；QUIC 更长稳态/窗口原型按后续结果
  决定。

### 7.14 50GE WAN 产品路径 TCP socket buffer 小覆盖（2026-12-24）

- **配置**：产品二进制 SHA-256
  `24a7ba4accff21d01e9e1dffb231615dfca8a8608804e21a91272885529abe77`
  （含 `--tcp-socket-buffer`）；A→B 正向、常驻 `both` server（启动参数
  `--tcp-socket-buffer 32MiB`）与 `send`（`--tcp-socket-buffer 32MiB`）
  两端生效；`100/200 ms × 0.01%/0.1%/1%`、`rate 50gbit`、`limit 1000000`、
  `pfifo` leaf、ring 1024、bond `layer3+4`、CPU 32–47；8 GiB 随机源文件、
  单次 measured、无 warmup；系统 `tcp_wmem/tcp_rmem` 保持默认 4/6 MiB，
  runner 仅准备/恢复 `net.core.rmem_max/wmem_max=256 MiB`。raw 见
  `experiments/results/m9-hb-50ge-wan-opt3-20261224/`、
  `...-opt4-20261224/`。
- **结果（MiB/s；全部 `rc=0`、`size_ok=true`、`sha_ok=true`）**：

  | 条件 | 默认 TCP P8（正式 run 1） | 产品 P8+BUF32 | 产品 P16+BUF32 | P16/默认 |
  |---|---:|---:|---:|---:|
  | 100 ms / 0.01% | 205.1 | 1458.2 | 2086.8 | 10.17× |
  | 100 ms / 0.1% | 190.7 | — | 1906.7 | 10.00× |
  | 100 ms / 1% | 131.0 | — | 1423.1 | 10.86× |
  | 200 ms / 0.01% | 97.3 | 741.2 | 1200.4 | 12.34× |
  | 200 ms / 0.1% | 86.6 | — | 1066.8 | 12.32× |
  | 200 ms / 1% | 57.5 | — | 778.5 | 13.54× |

- **观察**：
  - 未修改系统 `tcp_wmem/tcp_rmem` 即取得 7.1–13.5× 提升，确认产品选项
    直接解决了默认自动调优上限；100ms 显式请求 32 MiB（内核翻倍为
    64 MiB 有效）高于 round 2 sysctl 32 MiB 诊断值（P8 1058.3、
    P16 1835.1 MiB/s）。
  - CPU 仍低（sender 61.7–165.4%，recv 61.3–249.7%）；RSS 10.5–15.3 /
    12.6–21.8 MiB；UDP rcvbuf/sndbuf 错误与 sender_tx_drop 均为 0。
  - slave 占比多在约 46/54–58/42 范围，200ms P8 为 62.5/37.5、
    P16 为 38.1/61.9；D100-P01 `recv_rx_drop=6239`（其余 run 为 0），
    SHA 通过，作为环境/rx 观察项记录。
  - 200ms 显著低于 100ms（窗口/RTT 及 8 GiB 短跑 ramp）；`wall_s` 含
    建连/收尾（如 P16 100ms 100/0.01% 传输段 3.926 s、wall 8.557 s；
    200ms 200/0.01% 6.824 s / 13.901 s）。本结果是小覆盖/探索性验证，
    不是完整 3 轮正式矩阵结论；后续可在稳态长跑、默认策略和全量覆盖中
    继续确认。

### 7.15 50GE WAN QUIC 32 GiB 稳态探索（2026-12-24）

- **目的**：round 1 的 QUIC N4/N8 仅做 8 GiB 短跑且进度速率仍在上升，
  用 32 GiB 单次稳态确认多连接 QUIC 的持续吞吐及随连接数扩展性。
- **配置**：产品二进制同 round 3/4（含 `--tcp-socket-buffer`，QUIC 代码
  未改，SHA-256
  `24a7ba4accff21d01e9e1dffb231615dfca8a8608804e21a91272885529abe77`）；
  A→B 正向、常驻 `both` server，`100 ms / 0.01% / 50gbit`
  （`limit 1000000`），`parallel=32`、QUIC N4/N8，默认 chunk 8 MiB、
  inflight 1、UDP buffer 总预算 64 MiB；32 GiB 随机源文件，单次
  measured、无 warmup；`pfifo` leaf、ring 1024、bond `layer3+4`、
  CPU 32–47；系统 `tcp_wmem/tcp_rmem` 保持默认，runner 仅准备/恢复
  `net.core.rmem_max/wmem_max=256 MiB`。raw 见
  `experiments/results/m9-hb-50ge-wan-opt5-20261224/`。
- **结果**（全部 `rc=0`、`size_ok=true`、`sha_ok=true`）：

  | case | N | MiB/s | 传输段 s | wall s | sender/recv CPU % | slave tx share | RSS MiB | UDP rcvbuf/sndbuf err |
  |---|---:|---:|---:|---:|---:|---|---:|---:|
  | OPT5-D100-P001-QUIC-N4 | 4 | 988.2 | 33.160 | 41.897 | 298.0 / 310.8 | 50.0 / 50.0 | 215.0 / 134.8 | 0 / 0 |
  | OPT5-D100-P001-QUIC-N8 | 8 | 1110.0 | 29.520 | 38.774 | 375.7 / 336.9 | 62.6 / 37.4 | 289.3 / 138.0 | 0 / 0 |

- **观察**：
  - 32 GiB 稳态 N4/N8 为 988.2/1110.0 MiB/s，比 round 1 同配置 8 GiB
    短跑（777.7/908.9）高 27.1%/22.1%，确认 8 GiB 受建连/ramp 影响，
    但稳态仍仅约 1 GiB/s；进度日志中 N4 约 976–1035、N8 约
    1118–1173 MiB/s，非收尾瞬时值。
  - N8 相对 N4 仅 +12.3%，扩展明显次线性；相对正式矩阵默认 N1 32 GiB
    （253.5）为 3.90×/4.38×。两端 CPU 约 3–3.8 核、UDP
    rcvbuf/sndbuf 错误与 rx/tx drop 为 0；N4 slave 50/50，N8 为
    62.6/37.4，但总吞吐约 9 Gbps，距离单 slave 25GE 上限很远。
  - 与 8 GiB 产品 TCP P16+BUF32 的 2086.8 MiB/s 相比，QUIC N8 稳态约
    53%，且 CPU 更高；两者文件长度/传输不同，仅作量级对照。
  - 当前 QUIC 默认每 stream `inflight=1`：`sender_worker` 发送完一个
    8 MiB chunk 后等待 `ACK_COMMIT` 才取下一 chunk，无法隐藏 commit/ACK
    往返；N4/N8 均固定 32 streams，N8 每连接 stream 更少也可能是次线性
    来源。现有 `--inflight-chunks` 即可在不改产品代码下验证该假设：
    下一轮优先做 `100ms/0.01%/50gbit`、32 GiB、`parallel=32`、N4/N8、
    `--inflight-chunks 2` 单次探索；若仍平台化，再评估 N16、较大
    `--quic-udp-buffer` 或窗口可配置原型。默认值暂不修改。
- **raw**：`experiments/results/m9-hb-50ge-wan-opt5-20261224/`（2 行
  measured、逐 run 日志/metrics、`raw_notes.md`）。

### 7.16 50GE WAN QUIC inflight=2 探索（2026-12-24）

- **目的**：round 5 显示 32 GiB 稳态 QUIC N4/N8 约 0.99–1.11 GiB/s
  且 N8 相对 N4 仅 +12.3%；用现有 `--inflight-chunks 2` 验证每 stream
  默认 `inflight=1` 等待 `ACK_COMMIT` 的影响，不改产品代码。
- **配置**：产品二进制同 round 3–5（SHA-256
  `24a7ba4accff21d01e9e1dffb231615dfca8a8608804e21a91272885529abe77`）；
  A→B 正向、常驻 `both` server，`100 ms / 0.01% / 50gbit`
  （`limit 1000000`），`parallel=32`、QUIC N4/N8、
  `--inflight-chunks 2`，默认 chunk 8 MiB、UDP buffer 总预算 64 MiB；
  32 GiB 随机源文件，单次 measured、无 warmup；`pfifo` leaf、ring 1024、
  bond `layer3+4`、CPU 32–47；系统 `tcp_wmem/tcp_rmem` 保持默认，runner
  仅准备/恢复 `net.core.rmem_max/wmem_max=256 MiB`。raw 见
  `experiments/results/m9-hb-50ge-wan-opt6-20261224/`。
- **结果**（全部 `rc=0`、`size_ok=true`、`sha_ok=true`）：

  | case | N | MiB/s | 传输段 s | wall s | sender/recv CPU % | slave tx share | RSS MiB | UDP rcvbuf/sndbuf err |
  |---|---:|---:|---:|---:|---:|---|---:|---:|
  | OPT6-D100-P001-QUIC-N4-I2 | 4 | 977.6 | 33.517 | 42.163 | 290.4 / 320.0 | 25.3 / 74.7 | 224.0 / 141.6 | 24 / 0 |
  | OPT6-D100-P001-QUIC-N8-I2 | 8 | 1346.9 | 24.328 | 33.544 | 480.1 / 696.5 | 62.4 / 37.6 | 357.8 / 409.7 | 2345 / 0 |

- **观察**：
  - N4 inflight=2 为 977.6 MiB/s，与 opt5 的 988.2 基本持平（-1.1%，
    噪声）；N8 为 1346.9 MiB/s，相对 opt5 1110.0 提高 **21.3%**
    （传输段 29.520→24.328 s）。日志中 N4 约 921–1034、N8 约
    1275–1425 MiB/s。
  - 与窗口模型一致：N4 每连接 8 streams × 8 MiB = 64 MiB 需求，已超过
    每连接 32 MiB 窗口，inflight=1 即可填窗；N8 每连接 4 streams ×
    8 MiB = 32 MiB 需求刚好等于窗口，inflight=2 后需求增至 64 MiB，
    可在等待 ACK 时继续发送。N8 仍约为窗口上限 2560 MiB/s
    （8×32 MiB / 100 ms）的 53%，N4 约为 1280 MiB/s 上限的 76%。
  - 代价明显：N8 sender CPU 375.7%→480.1%、recv CPU 336.9%→696.5%
    （约 7 核），RSS 289.3/138.0→357.8/409.7 MiB；recv UDP rcvbuf
    错误 0→2345（N4 为 24），sndbuf 错误与 rx/tx drop 为 0；N4
    CPU/RSS 基本不变。N8 slave 62.4/37.6、N4 25.3/74.7（hash 随机性），
    总吞吐约 11.3 Gbps，仍远低于单 slave 25GE 上限。
  - N8 1346.9 约为 8 GiB TCP P16+BUF32（2086.8）的 64.5%，QUIC 仍
    更慢且 CPU 显著更高。下一步可选小探索：N8 inflight=4 确认是否受
    连接窗口/流控限制，或把两端 `--quic-udp-buffer` 提到 128 MiB
    （runner 需为常驻 server 启动参数补透传）观察 rcvbuf 错误与吞吐；
    随后收敛 QUIC 连接调参，转向稳态验证/正式矩阵或窗口实现评估。
    默认值暂不修改。
- **raw**：`experiments/results/m9-hb-50ge-wan-opt6-20261224/`（2 行
  measured、逐 run 日志/metrics、`raw_notes.md`）。

### 7.17 16 小时后台矩阵：WAN 完整矩阵与 LAN 全量回归（2026-12-24）

- **目的**：利用约 16 小时空窗口在远端后台顺序执行 6 个阶段，系统补齐
  50GE WAN 默认正式矩阵、调优 TCP/auto 与 QUIC 6 条件矩阵、QUIC opt7
  （`inflight=4`、两端 UDP buffer 128 MiB）和 TCP 32 GiB 稳态对照，并
  重跑当前产品二进制下的 50GE LAN 全量回归；不修改产品默认值或 `auto`
  策略。raw 见
  `experiments/results/m9-hb-50ge-wan-16h-20261224/`。
- **执行与正确性**：2026-12-24T06:35:07Z 启动，2026-12-24T16:40:02Z
  完成，总耗时约 10 小时 04 分 55 秒；六阶段全部 `state=finished`、
  `rc=0`，无失败阶段。合计 **183 measured + 61 warmup**；全部 measured
  `rc=0`、`size_ok=true`、`sha_ok=true`，全部 warmup `rc=0`、
  `size_ok=true`。各阶段规模与耗时：

  | 阶段 | 内容 | measured + warmup | 时段（UTC） |
  |---|---|---:|---|
  | A1 | opt7 QUIC：100ms/0.01%/50gbit，N8 `parallel=32`，`inflight=2/4` × UDP buffer 64/128 MiB | 12 + 4 | 06:35–06:54 |
  | A2 | opt7 TCP：同条件，P16/P32 + `--tcp-socket-buffer 32MiB` | 6 + 2 | 06:54–07:02 |
  | B1 | WAN 调优 TCP/auto 6 条件：P16 + `--tcp-socket-buffer 32MiB` | 36 + 12 | 07:02–07:54 |
  | B2 | WAN 调优 QUIC 6 条件：N8 `parallel=32`，`inflight=2/4`，UDP 64 MiB | 36 + 12 | 07:54–08:55 |
  | C | WAN 默认正式矩阵：`m9-hb-50ge-wan.json`，6 条件 × `tcp/quic/auto` | 54 + 18 | 08:55–15:38 |
  | D | LAN 全量回归：`m9-hb-50ge.json` LAN/扫描子集 | 39 + 13 | 15:38–16:40 |

- **公共配置**：产品二进制同 §7.13–§7.16（静态 musl，SHA-256
  `24a7ba4accff21d01e9e1dffb231615dfca8a8608804e21a91272885529abe77`）；
  32 GiB 非周期随机源文件；A/B 两端 `pfifo` leaf（D 开始前恢复默认
  `mq/fq_codel`）、ring 1024、bond `layer3+4`（各阶段结束恢复 `layer2`，
  阶段间重新设置）、CPU 32–47；系统 `tcp_wmem/tcp_rmem` 保持默认
  4/6 MiB，runner 仅准备/恢复 `rmem_max/wmem_max=256 MiB`。
- **A1（opt7 QUIC，100ms/0.01%）**：全部 `rc=0`/size/SHA 通过；
  四臂中位数（括号为 3 次范围）及资源：

  | 配置 | MiB/s | sender/recv CPU % | sender/recv RSS MiB | recv UDP rcvbuf 错误（3 次） |
  |---|---:|---:|---:|---|
  | N8 I2 U64 | 1359.6（1357.7–1367.7） | 482.9 / 696.4 | 359.0 / 392.5 | 479 / 850 / 27 |
  | N8 I4 U64 | 1356.5（1327.2–1374.6） | 473.1 / 703.7 | 358.8 / 392.5 | 152 / 769 / 132 |
  | N8 I2 U128 | 1348.1（1337.4–1356.2） | 483.3 / 694.2 | 354.5 / 396.0 | 0 / 0 / 0 |
  | N8 I4 U128 | 1355.5（1351.3–1360.3） | 479.1 / 687.1 | 359.5 / 396.0 | 24 / 0 / 0 |

  `inflight=4` 相对 `inflight=2` 无收益，两端 UDP buffer 128 MiB 使
  rcvbuf 错误基本归零但吞吐无提升（中位数 -0.8%～+0.5%，噪声内），
  与 opt6 的 N8 1346.9 一致；N8 稳态平台约 1.35 GiB/s，瓶颈不在
  inflight 或 UDP 接收缓冲。接收端 CPU 仍约 7 核、RSS 约 393–396 MiB。
- **A2（opt7 TCP，100ms/0.01%）**：P16 中位数 2637.4 MiB/s
  （2607.2–2644.5），P32 为 2191.9（2121.2–2282.3）；P16 比 P32 高
  20.3%，两 slave 约 50/50（P16 51.8/48.2、P32 48.7/51.3）。P16
  sender/recv CPU 191.4%/391.1%、RSS 18.9/39.5 MiB；P32 为
  147.7%/479.1%、RSS 35.2/39.5 MiB。全部无 UDP 错误、无 sender
  tx_drop；接收端 `rx_drop` 数千至约 6 万（P32），SHA 均通过。
  P16 的 32 GiB 稳态 2637.4 比 opt3 的 8 GiB 2086.8 高 26.4%，
  确认 8 GiB 短跑含 ramp/收尾影响，稳态下 P16+BUF32 优势更明显。
- **B1（WAN 调优 TCP/auto，6 条件，32 GiB）**：P16 +
  `--tcp-socket-buffer 32MiB`，`tcp` 与 `auto` 各 3 次；全部 42 次
  `auto`（B1+C+D）均选 `Tcp` 且 `auto_bbr=true`。中位数（范围）：

  | 条件 | tcp（MiB/s） | auto（MiB/s） | auto 选中 | tcp sender/recv CPU % |
  |---|---:|---:|---|---:|
  | 100ms / 0.01% | 2627.8（2615.5–2664.3） | 2643.9（2622.1–2663.6） | Tcp | 191.4 / 384.3 |
  | 100ms / 0.1% | 2324.1（2260.4–2362.1） | 2350.2（2292.3–2394.7） | Tcp | 158.2 / 264.2 |
  | 100ms / 1% | 1744.2（1685.5–1750.8） | 1714.0（1703.3–1731.4） | Tcp | 118.8 / 169.9 |
  | 200ms / 0.01% | 1570.0（1552.7–1576.7） | 1582.3（1573.4–1582.8） | Tcp | 121.4 / 192.7 |
  | 200ms / 0.1% | 1264.8（1256.8–1289.7） | 1275.2（1273.6–1277.7） | Tcp | 89.0 / 122.1 |
  | 200ms / 1% | 884.7（884.7–891.5） | 895.7（895.7–903.4） | Tcp | 64.4 / 88.3 |

  `auto` 与显式 `tcp` 中位数差异 -1.7%～+1.2%（噪声内），确认在两端
  支持 BBR 时 `auto` 等价于同一 TCP 路径；`auto` 也继承显式 socket
  buffer 参数并生效。相对 C 默认 TCP，调优 TCP 提升 **12.48–16.42×**；
  相对 opt3/opt4 的 8 GiB 小覆盖，32 GiB 各条件高约 1.15–1.31×
  （短跑 ramp/收尾）。
- **B2（WAN 调优 QUIC，6 条件，32 GiB）**：N8、`parallel=32`、
  UDP buffer 64 MiB，`inflight=2/4` 各 3 次：

  | 条件 | I2 中位（范围） | I4 中位（范围） | I2 sender/recv CPU % |
  |---|---:|---:|---:|
  | 100ms / 0.01% | 1358.7（1340.3–1358.8） | 1336.2（1305.1–1364.0） | 476.7 / 694.6 |
  | 100ms / 0.1% | 1290.1（1278.5–1293.7） | 1283.0（1260.3–1303.2） | 430.5 / 511.2 |
  | 100ms / 1% | 1099.6（1099.4–1104.2） | 1098.9（1094.8–1101.2） | 406.0 / 401.7 |
  | 200ms / 0.01% | 980.8（975.3–982.0） | 978.7（969.6–988.8） | 330.4 / 305.2 |
  | 200ms / 0.1% | 713.6（698.0–725.4） | 714.2（710.0–715.8） | 217.3 / 238.5 |
  | 200ms / 1% | 578.4（575.6–582.3） | 578.5（571.9–580.5） | 193.2 / 194.9 |

  `inflight=4` 相对 `inflight=2` 差异在 ±1.7% 内，没有稳定收益；
  100ms/0.01% I2 接收端 CPU 694.6%、RSS 409.7 MiB、UDP rcvbuf 错误
  308–594，其余条件错误多为 0–50（个别 305）。相对 C 默认 QUIC N1，
  调优 QUIC 提升 **5.31–7.67×**；调优 TCP 在全部六个条件比调优 QUIC
  高 **1.53–1.93×**。
- **C（WAN 默认 6 条件正式矩阵，32 GiB）**：`m9-hb-50ge-wan.json`
  默认参数（TCP `parallel=8`、chunk 16 MiB/inflight 2；QUIC N1、chunk
  8 MiB/inflight 1；UDP buffer 64 MiB），每条件 `tcp/quic/auto` 各 3 次：

  | 条件 | TCP | QUIC | auto（selected） | 相对 12-24 部分 run 1 |
  |---|---:|---:|---:|---|
  | 100ms / 0.01% | 205.1（204.4–205.2） | 256.1（254.4–256.3） | 205.1（Tcp） | 205.1 / 253.5 / 206.0 |
  | 100ms / 0.1% | 186.3（185.6–186.5） | 195.6（194.5–196.3） | 186.6（Tcp） | 190.7 / 194.2 / 190.6 |
  | 100ms / 1% | 127.9（126.7–127.9） | 149.1（148.9–149.6） | 127.6（Tcp） | 131.0 / 149.7 / 132.3 |
  | 200ms / 0.01% | 95.6（95.5–95.8） | 131.4（131.1–131.6） | 95.8（Tcp） | 97.3 / 129.9 / 97.3 |
  | 200ms / 0.1% | 84.2（84.1–84.4） | 99.1（97.8–99.6） | 84.4（Tcp） | 86.6 / 100.2 / 86.7 |
  | 200ms / 1% | 56.8（56.7–56.8） | 75.4（75.0–75.5） | 56.7（Tcp） | 57.5 / 74.4 / 57.2 |

  与中止前部分结果基本一致（默认 TCP/QUIC 条件差异约 ±2%，来自
  3 轮中位数与旧 run 1 的差异）；默认 QUIC N1 在六个条件均高于默认
  TCP P8（约 1.05–1.37×），而 `auto` 在可用 BBR 的新内核发送端选择
  TCP+BBR，因此默认 `auto` 吞吐等于默认 TCP，低于默认 QUIC。
  CPU 仍低（TCP sender 4.9–16.9%、recv 7.4–27.0%），确认默认参数受
  socket buffer/单连接窗口限制而非 50GE 链路限制。
- **D（50GE LAN 全量回归，当前二进制）**：`m9-hb-50ge.json` LAN/扫描
  子集，warmup 1 + measured 3；全部 `rc=0`/size/SHA 通过，全部 `auto`
  选 Tcp。与 2026-12-18 初始 LAN 基线（旧二进制 `a018e949...`，
  HEAD `5cd8678`）对比（中位数 MiB/s）：

  | Case | 12-18 基线 | D（12-24） | 变化 |
  |---|---:|---:|---:|
  | LAN-FWD tcp | 3678.5 | 3743.8 | +1.8% |
  | LAN-FWD quic | 494.1 | 475.2 | -3.8% |
  | LAN-FWD auto | 3213.7 | 3684.0 | +14.6% |
  | LAN-REV tcp | 2182.6 | 2486.8 | +13.9% |
  | LAN-REV quic | 420.7 | 421.0 | +0.1% |
  | LAN-REV auto | 2179.2 | 2457.1 | +12.8% |
  | SCAN TCP P1 | 974.9 | 984.1 | +0.9% |
  | SCAN TCP P8 | 3243.0 | 3744.0 | +15.4% |
  | SCAN TCP P32 | 2715.0 | 2551.3 | -6.0% |
  | SCAN QUIC N1 | 505.1 | 496.4 | -1.7% |
  | SCAN QUIC N4 | 1695.4 | 1642.4 | -3.1% |
  | SCAN QUIC N8 | 2098.8 | 1915.5 | -8.7% |
  | SCAN QUIC N16 | 1916.1 | 1674.8 | -12.6% |

  D 中 TCP 正反向与 P8 的逐 run slave 占比约 48–52/48–52（流均衡
  生效），REV、P8 和 FWD auto 相对 12-18 明显提升；P32 与 QUIC
  N4/N8/N16 低于旧基线。D 的 QUIC N8/N16 接收端 CPU 略低于旧基线
  （N8 659.8% vs 685–692%；N16 771.5% vs 734–758%），UDP rcvbuf
  错误仍显著（N8 2.7k–3.5k、N16 117k–136k）且不低于旧基线，吞吐
  下降原因未在本矩阵隔离。当前二进制相对 `5cd8678` 包含
  `flow_balance`、commit 等待流水线（默认路径）和可选 socket buffer
  等改动；另外 12-18 后节点经历多日/多小时负载，存在环境状态差异。
  注：§7.4 的 P16 5234.2/REV +26.4% 来自 mmap 候选二进制
  `qsync-mmap`，不能直接与 D 的 pwrite 产品路径对比；D 的对应
  比较基准是 12-18 基线 `qsync-hb-p`。
- **结论**：
  1. 16 小时矩阵全部通过，50GE WAN 默认 6 条件正式矩阵与 50GE LAN
     全量回归已补齐；默认 `auto` 全部选 TCP+BBR，默认 QUIC N1 在
     6 个 WAN 条件均快于默认 TCP P8。
  2. 高 BDP 调优的有效参数已收敛：TCP `parallel=16` +
     `--tcp-socket-buffer 32MiB` 在 6 条件为 884.7–2643.9 MiB/s，
     P16 稳态优于 P32；QUIC N8 + `parallel=32` + `--inflight-chunks 2`
     为 578.4–1358.7 MiB/s。继续增大 QUIC `inflight` 或 UDP buffer
     无收益，QUIC N8 平台约 1.35 GiB/s（100ms/0.01%），且调优 TCP 在
     全部条件领先 1.53–1.93×；后续若继续 QUIC 优化，应评估可配置
     flow-control window（当前每连接 32 MiB/stream 8 MiB）或运行时
     处理开销，而非继续调 inflight/UDP buffer。
  3. D LAN 回归确认 TCP 流均衡与当前 TCP 路径没有系统性回退（REV/P8
     提升），但 QUIC N8/N16 与 TCP P32 相对旧二进制下降 6–13%，需要
     用旧/新二进制同条件 A/B 区分代码回归与环境/运行状态差异。
- **raw**：`experiments/results/m9-hb-50ge-wan-16h-20261224/` 包含
  六阶段 `out/<phase>/`（`results.jsonl`、`results.csv`、`env.json`、
  `status.json`、`logs/`）、`config-A1.json`…`config-D.json`、
  `orchestrate-16h.sh`、`run_m9_hb.py`、`set_leaf_pfifo.py`、
  `overall.log`、`overall-status.json`、`raw_notes.md` 和
  `SHA256SUMS`；183 行 measured 全部通过，校验和与远端一致。测试后
  复核 A/B bond `layer2`、leaf 默认 `mq/fq_codel`、`rmem_max/wmem_max`
  `212992`、TCP CC `cubic`、`tcp_wmem/tcp_rmem` 默认；无残留进程；
  自建 `/dev/shm/m9-hb-50ge-wan-16h` 已清理，节点原有
  `/dev/shm/testfile*` 保留。

### 7.18 最小验证：LAN 回归 A/B 与 QUIC 流控窗口原型（2026-12-25）

- **原则**：按“最小测试数据 → 原型验证 → 通过后再改产品代码”执行，不重跑
  完整矩阵，不改产品默认值或 `auto`。raw 见
  `experiments/results/m9-hb-50ge-p1-lan-ab-20261225/`、
  `...-p1b-lan-32g-ab-20261225/` 和 `...-p2-quic-window-20261225/`。
- **P1：LAN 回归最小 A/B（16 GiB）**：
  - 目的：D（2026-12-24）相对 2026-12-18 基线出现 QUIC N8/N16
    -8.7%/-12.6%、TCP P32 -6.0%；用旧二进制 `a018e949...`
    （HEAD `5cd8678`）与当前二进制 `24a7ba4a...` 在 50GE LAN 上做
    old→new 同轮 A/B（仅 3 case，16 GiB，warmup 1 + repeat 2，
    2026-12-25T00:37:28Z–00:48:40Z）。
  - 结果（MiB/s；全部 `rc=0`/size/SHA 通过）：

    | Case | old | new | new/old |
    |---|---:|---:|---:|
    | QUIC N8, P=32 | 1313.3（1314.9/1311.7） | 1293.5（1285.4/1301.6） | -1.5% |
    | QUIC N16, P=32 | 1263.7（1256.7/1270.7） | 1214.2（1225.8/1202.5） | -3.9% |
    | TCP P=32 | 2513.4（2473.8/2553.0） | 2522.8（2507.2/2538.4） | +0.4% |

  - 16 GiB 下未复现 D 的 32 GiB 降幅；但本时段 QUIC 绝对吞吐仅
    1.21–1.31 GiB/s、UDP rcvbuf 错误较高（N8 约 8k–13.6k、
    N16 约 74k–95k），与 D/12-18 的 32 GiB 稳态区间差异明显，因此追加
    32 GiB 最小确认。
- **P1B：LAN 32 GiB 最小确认（QUIC N8/N16）**：
  - 同 old/new 二进制，50GE LAN、QUIC N8/N16、`parallel=32`、默认
    chunk 8 MiB/inflight 1/UDP buffer 64 MiB；warmup 1 + measured 1；
    2026-12-25T00:49:57Z–01:01:22Z，全部 `rc=0`/size/SHA 通过。
  - 结果（MiB/s）：

    | Case | old | new | new/old |
    |---|---:|---:|---:|
    | QUIC N8 | 1370.3（warmup 1367.5） | 1349.7（warmup 1373.1） | -1.5% |
    | QUIC N16 | 1240.9（warmup 1276.7） | 1251.3（warmup 1255.3） | +0.8% |

  - **结论**：同轮 32 GiB A/B 下 old/new 差异为 -1.5%/+0.8%，与 P1 的
    -1.5%/-3.9% 同量级，未复现 D 的 -8.7%/-12.6%；当前默认 QUIC 接收
    路径（含 commit 等待流水线等相关 receiver 改动）未显示可重复回归，
    无需修改产品代码。本会话两臂 QUIC LAN 绝对吞吐均约 1.24–1.37 GiB/s，
    明显低于 12-18 基线（N8 约 2.10、N16 约 1.92 GiB/s）和 D 当前二进制
    （N8 1.92、N16 1.67 GiB/s）；P1 TCP P32 约 2.51–2.52 也略低于 12-18
    的 2.72 GiB/s。旧二进制在新会话同样下降，说明是会话/节点状态差异
    （可能与内存/NUMA/页放置或主机状态有关，未进一步隔离），不是代码
    回归；同轮相对比较仍有效。两臂无残留进程，bond 恢复 `layer2`，
    自建 `/dev/shm` 目录已清理，节点原有文件保留。
- **P2：QUIC 流控窗口原型（100ms/0.01%/50gbit，16 GiB）**：
  - 原型在仓库外副本修改 `crates/qsync/src/quic.rs`，通过环境变量
    `QSYNC_QUIC_WINDOW_MIB`（合法 4..=1024，默认 32）设置
    `connection_window = W MiB`、`stream_window = W/4 MiB`、
    `send_window = W MiB`；W=32 即当前默认 32/8/32 MiB，64/128 对应
    64/16/64 与 128/32/128 MiB。未改仓库产品代码。
  - 配置：QUIC N8、`parallel=32`、chunk 8 MiB、`inflight=2`、
    UDP buffer 64 MiB、常驻 `both` server；每臂 warmup 1 + repeat 2，
    三臂顺序 win32 → win64 → win128；2026-12-25T01:01:53Z–01:09:36Z，
    合计 6 measured + 3 warmup 全部 `rc=0`/size 通过、measured SHA
    通过。
  - 结果（MiB/s；括号为 measured 单次，warmup 单列）：

    | 臂（窗口 conn/stream/send MiB） | measured 中位数 | measured 单次 | warmup | 相对 win32 |
    |---|---:|---:|---:|---:|
    | win32（32/8/32，当前默认） | 1294.4 | 1296.6 / 1292.1 | 1337.7 | — |
    | win64（64/16/64） | 1176.1 | 1201.7 / 1150.4 | 1170.1 | -9.1% |
    | win128（128/32/128） | 1171.3 | 1171.2 / 1171.3 | 1173.1 | -9.5% |

  - 资源与 UDP 错误：win32 recv CPU 647.4/616.8%、sender/recv RSS 约
    355/332–347 MiB、recv UDP rcvbuf 错误 123/253；win64 recv CPU
    588.1/578.1%、RSS 约 538/618 MiB、错误 6342/5941；win128 recv CPU
    565.3/564.0%、RSS 约 560–570/609–656 MiB、错误 8122/5061；全部
    sender UDP rcvbuf 错误和 rx/tx drop 为 0。
  - **结论**：窗口放大到 64/128 MiB 无吞吐收益，反而低约 9%，内存和
    UDP rcvbuf 错误显著增加；`inflight=2` 下连接窗口不是限制因素。
    冻结 QUIC 调参，不新增 `--quic-window`，不改默认窗口（32/8/32
    MiB），保持推荐 `--quic-connections 8 --parallel 32
    --inflight-chunks 2`。本会话 win32 绝对吞吐低于 16h B2 同条件
    I2 中位数 1358.7 MiB/s（-4.7%），与 P1/P1B 的会话/节点状态差异
    一致；同会话顺序比较用于判断窗口正收益。raw 见
    `experiments/results/m9-hb-50ge-p2-quic-window-20261225/`。
- **环境恢复**：三臂后 A/B bond `layer2`、A slave 默认
  `mq/fq_codel`、`rmem_max/wmem_max=212992`、TCP CC `cubic`、
  `tcp_wmem/tcp_rmem` 默认；无残留进程；自建
  `/dev/shm/m9-hb-50ge-wan-p2` 已清理，节点原有文件保留。

### 7.19 C2 `O_DIRECT` 写路径产品化与 CLI 验证（2026-12-25）

- **目的与范围**：将 2026-12-23 验证通过的 C2 同 inode 对齐 `O_DIRECT`
  原型从 `QSYNC_WRITE_MODE=c2` 环境变量开关改为正式 CLI
  `--write-mode buffered|direct`（默认 `buffered`），同时移除 C1 单写者
  原型；不改帧格式、控制协议、`.part`/`.meta`、checkpoint/续传语义和
  默认值，不做慢盘/网络文件系统自动探测。
- **产品化改动**：
  - CLI：`qsync send` 与 `qsync server` 新增 `--write-mode
    buffered|direct`；`send --write-mode direct` 只在非默认时向一次性
    server 远端命令追加 `--write-mode direct`（默认命令不变，兼容旧远端
    server）；`send --server-socket` 携带非默认 `--write-mode` 报配置错误
    （退出码 2）；常驻 server 在启动时固定写模式，`--start` 将
    `--write-mode direct` 转发给 detached 子进程。
  - 接收端：`ReceiverWriteMode` 仅保留 `Buffered`/`Direct`；继续按
    `parallel > 1`、多 chunk、未完成传输启用 direct fd，保留非对齐尾块走
    buffered fd、`open`/写返回 `EINVAL`/`EOPNOTSUPP`/`ENOSYS` 时回退或
    运行中降级；每 worker 1 MiB 对齐缓冲计入 `--memory-limit` 预算。
    `ReceiverStats.write_mode` 报告实际生效模式；server 记录
    `requested_write_mode`/`effective_write_mode`，请求 direct 但最终
    buffered 时告警。
  - 清理：删除 `QSYNC_WRITE_MODE` 环境变量映射、C1 的 `QueuedWriter`/
    `single_writer_overhead`/`RECEIVER_SINGLE_WRITER_*` 及对应测试；
    `cargo fmt --all -- --check`、workspace clippy `-D warnings` 和
    `cargo test --workspace`（217 项）通过。
- **方法**：独立 NVMe 节点，NVMe/XFS（2×NVMe RAID0）与 NVMe/ext4
  （NVMe RAID1）目标，另做 tmpfs 回退；8 GiB 非周期随机 tmpfs 源；
  单机 loopback TCP，常驻 server TCP，sender/server 绑定 NVMe 所在 NUMA
  的 48 个逻辑 CPU；默认 16 MiB chunk、16 MiB/100 ms checkpoint。同一
  静态 musl 二进制（SHA-256 `1b46d6ed...`）两臂：`buffered` 启动参数不加
  `--write-mode`，`direct` 在 `server --start` 时加 `--write-mode direct`；
  启动后检查子进程 cmdline 确认转发且无旧 `QSYNC_WRITE_MODE`。XFS/ext4
  跑 P4/P8/P16，tmpfs 跑 P8，各 warmup 1 + measured 3，run1 校验 SHA-256；
  warmup P4/P8（tmpfs P8）通过 `/proc/<pid>/fdinfo` 采样 `.part` fd。
  每个 FS 另做一次一次性 server `send --write-mode direct --verbose`
  smoke（校验透传与 requested/effective 日志，tmpfs 另需回退告警），并执行
  `send --server-socket --write-mode direct` 拒绝检查；XFS/ext4 各做一次
  P8 `kill -9` 续传。
- **结果（MiB/s，measured 中位数；recv 为 server user/sys 秒）**：

  | FS | case | buffered | direct | 变化 | buffered wall | direct wall | buffered recv user/sys | direct recv user/sys |
  |---|---|---:|---:|---:|---:|---:|---:|---:|
  | XFS | P4 | 1778.1 | 6076.6 | +241.7% | 4.721 | 1.467 | 1.94 / 13.67 | 2.32 / 1.72 |
  | XFS | P8 | 1977.0 | 6517.2 | +229.7% | 4.270 | 1.367 | 1.76 / 29.54 | 2.16 / 2.03 |
  | XFS | P16 | 1917.0 | 6673.6 | +248.1% | 4.371 | 1.318 | 1.82 / 61.44 | 2.18 / 2.17 |
  | ext4 | P4 | 1226.6 | 3423.0 | +179.1% | 6.779 | 2.519 | 1.82 / 24.86 | 2.13 / 2.19 |
  | ext4 | P8 | 1187.6 | 3394.3 | +185.8% | 7.025 | 2.519 | 1.81 / 51.20 | 2.06 / 2.42 |
  | ext4 | P16 | 1126.8 | 3452.2 | +206.4% | 7.380 | 2.471 | 1.81 / 103.44 | 2.48 / 3.40 |
  | tmpfs | P8 | 6965.3 | 6964.7 | -0.0% | 3.370 | 3.370 | 1.88 / 9.28 | 1.87 / 9.20 |

  - RSS HWM buffered→direct（KiB）：XFS 6936→10016（P4）、11048→13740
    （P8）、20976→31320（P16）；ext4 6936→10012、8840→14608、
    17900→27012；tmpfs 16220→15400，与每 worker 1 MiB 对齐缓冲一致。
  - 全部 56 行（42 measured + 14 warmup）`rc=0`、`size_ok=true`、无
    sidecar；14 个 measured run1（每个 FS/arm/case 的 run1）SHA-256 全部
    通过，其余 measured 不重复计算 SHA。direct fd 只在 XFS/ext4 direct
    臂 P4/P8 warmup 采样到（flags `2100002,2140002`）；buffered 臂只有
    `2100002`，tmpfs direct 臂回退、无 `O_DIRECT` fd。
- **一次性 direct smoke 与拒绝检查**：
  - XFS 7025.3 MiB/s（sent 1.166 s、wall 1.240 s），日志为
    `requested_write_mode=direct` / `effective_write_mode=direct`，无回退
    告警；ext4 3393.6 MiB/s（sent 2.414 s、wall 2.500 s），同样 direct、
    无告警；两臂 size/SHA 通过。
  - tmpfs 7028.3 MiB/s（sent 1.166 s、wall 3.315 s），日志为
    `requested_write_mode=direct` / `effective_write_mode=buffered`，出现
    “used buffered I/O”告警；size/SHA 通过。
  - 三个 FS 的 `send --server-socket --write-mode direct` 拒绝检查均
    rc=2，stderr 同时含 `--write-mode` 与 `--server-socket`，未创建目标文件。
- **`kill -9` 续传**：
  - XFS direct P8：首次发送 0.304 s 后 kill server，sender rc=4，
    `.part`（8 GiB）和 `.meta`（16568 B）保留；续传跳过已提交 108 chunks，
    重发 6,777,995,264 bytes，sent 0.966 s（6691.8 MiB/s），wall 1.043 s；
    size/SHA 通过、无 sidecar、direct fd 生效。
  - ext4 direct P8：首次发送 0.323 s 后 kill server，sender rc=4，
    `.part`/`.meta` 保留；续传跳过已提交 59 chunks，重发 7,600,078,848
    bytes，sent 2.132 s（3399.5 MiB/s），wall 2.205 s；size/SHA 通过、
    无 sidecar、direct fd 生效。
- **结论**：产品化后的 `--write-mode direct` 在 XFS/ext4 上取得与原型一致
  的显著收益（XFS +229.7%–248.1%、ext4 +179.1%–206.4%），接收端 sys CPU
  大幅下降（如 XFS P16 61.44→2.17 s、ext4 P16 103.44→3.40 s）；tmpfs
  自动回退 buffered 且与 buffered 持平（-0.0%）；CLI 一次性透传、常驻
  启动参数固定/拒绝非默认 `--server-socket` 组合、日志/告警语义和 kill -9
  续传全部通过。默认值、协议和 meta 未改；`--write-mode direct` 为显式
  opt-in，慢盘/网络文件系统仍由用户按需验证，不做自动探测。绝对值与
  2026-12-23 原型会话存在小幅差异（XFS buffered 高 4.4%–9.6%、direct 低
  2.5%–6.4%；ext4 两臂差异在 ±3.0% 内），属会话/节点状态差异；同会话两臂
  对比有效。raw 见 `experiments/results/m9-nvme-c2-product-20261225/`
  （含 `raw_notes.md` 和 `SHA256SUMS`）。
- **清理**：测试后自建 tmpfs 目录已清理，无残留 qsync 进程；远端临时目录
  在本地归档并核对 SHA-256 后删除，节点原有文件保留。

### 7.20 50GE 最小回归与 commit 流水线 NVMe 真实磁盘 A/B（2026-12-25）

- **目的与范围**：两项短测在 C2 产品化后执行：① 用当前静态 musl
  二进制在 50GE LAN/WAN 做少量代表性回归，不改产品代码；② 在独立
  NVMe 节点验证 `receiver.rs` 已有 commit 等待流水线与真实磁盘
  `fdatasync`/commit 的关系，不改仓库、不改默认值。
- **50GE 最小回归**：
  - 二进制 SHA-256 `1b46d6ed...`（C2 产品化版本）；常驻 server
    `--transport both`，32 GiB 非周期随机 tmpfs，warmup 1 + measured 1，
    每个 measured 校验 SHA-256。LAN 阶段使用默认 leaf；WAN 阶段设置
    `100ms/0.01%/50gbit` netem 与 `pfifo` leaf，结束后恢复。
  - 结果（MiB/s，measured；括号为 warmup）：

    | 场景 | 配置 | measured | warmup |
    |---|---|---:|---:|
    | LAN 默认 TCP | P8 | 3191.0 | 3209.5 |
    | LAN 调优 QUIC | N8, P32, inflight2 | 1244.6 | 1253.9 |
    | LAN 调优 TCP + direct 回退 | P16, BUF32 | 2846.6 | 2844.8 |
    | WAN 调优 TCP | 100ms/0.01%/50gbit, P16, BUF32 | 2669.7 | 2609.2 |
    | WAN 调优 QUIC | 100ms/0.01%/50gbit, N8, P32, inflight2 | 1363.4 | 1350.6 |

  - 5 次 measured 全部 `rc=0`、`size_ok=true`、`sha_ok=true`。
    `lan-direct` 常驻 server 前景日志明确记录
    `requested_write_mode=direct`、`effective_write_mode=buffered` 和
    “used buffered I/O”告警；该 phase 因测试脚本字符串匹配未剥离 ANSI
    颜色码被标为失败（overall rc=1），属测试脚本误报，传输本身成功，
    未重跑。
  - 与 16h 基线比较：WAN 调优 TCP 2669.7 vs 2627.8 MiB/s（+1.6%）、
    WAN 调优 QUIC 1363.4 vs 1358.7 MiB/s（+0.3%），基本一致；LAN
    默认 TCP 3191.0 vs D 3743.8 MiB/s（-14.8%），本次为单轮且本会话
    LAN 绝对值整体偏低，P1/P1B 同轮 old/new A/B 已排除代码回归。
    默认值/`auto`/协议均未改。
  - 耗时约 13 分 24 秒；环境恢复复核 bond `layer2`、
    `rmem_max/wmem_max=212992`、TCP CC `cubic`、leaf 默认
    `mq/fq_codel`，自建 `/dev/shm` 工作目录已清理。raw 见
    `experiments/results/m9-hb-50ge-r1-20261225/`。
- **commit 流水线 NVMe A/B**：
  - 方法：独立 NVMe 节点，XFS（2×NVMe RAID0）与 ext4（NVMe RAID1）
    目标，8 GiB 非周期随机 tmpfs 源，单机 loopback TCP，常驻 server
    TCP，绑定 NVMe 所在 NUMA 的 48 个逻辑 CPU；16 MiB chunk、
    16 MiB/100 ms checkpoint；P8，`buffered`/`direct` 两模式，各
    `warmup 1 + measured 3`，measured run1 校验 SHA-256。current 为
    C2 产品化二进制（SHA-256 `1b46d6ed...`）；control 为同一 HEAD 在
    仓库外关闭 commit 重叠（worker 完成 chunk 后等待 commit 再继续
    读取下一 chunk）构建的二进制（SHA-256 `097654f4...`）。
  - 结果（MiB/s，measured 中位数；括号为 3 轮范围）：

    | FS | 模式 | current（含流水线） | control（无流水线） | 变化 |
    |---|---|---:|---:|---:|
    | XFS | buffered | 1944.3 (1940.0–1972.5) | 1436.7 (1436.7–1447.0) | +35.3% |
    | XFS | direct | 6847.4 (6575.3–6903.6) | 6844.7 (6731.5–6848.9) | 0.0% |
    | ext4 | buffered | 1191.1 (1184.1–1293.2) | 1058.0 (1049.8–1097.7) | +12.6% |
    | ext4 | direct | 3351.1 (3338.3–3406.5) | 3326.3 (3286.5–3409.2) | +0.7% |

  - 全部 32 行（每 FS 16 行：4 warmup + 12 measured）`rc=0`、
    `size_ok=true`、无 sidecar；每 FS 4 个 measured run1 SHA-256 通过；
    warmup fd 采样确认 direct 臂有 `O_DIRECT` fd（flags
    `2100002,2140002`），buffered 臂只有 `2100002`。接收端 sys CPU
    中位（current/control）：XFS buffered 30.19/24.06 s、ext4 buffered
    51.21/34.66 s；direct 两 FS 约 2.0–2.5 s 基本一致。
  - 结论：commit 等待流水线在真实 NVMe 的 buffered 模式有明确收益
    （XFS +35.3%、ext4 +12.6%），direct 模式基本无差异（0.0%/+0.7%）；
    保留当前 `receiver.rs` 流水线，不回退、不进一步调参，不改默认值。
    耗时约 4 分 25 秒。raw 见
    `experiments/results/m9-nvme-pipeline-ab-20261225/`。
- **归档**：两个 raw 目录均含 `raw_notes.md` 和 `SHA256SUMS`
  （分别覆盖 59 和 119 个文件，全部校验通过）；本地归档与远端 raw
  保留。

## 8. 决策与后续

- **50GE 完整实验矩阵状态（截至 2026-12-24 16:40Z）**：默认 WAN 6 条件
  正式矩阵（54/54 measured + 18 warmup）和当前二进制 LAN 全量回归
  （39/39 measured + 13 warmup）已完成，加上调优 TCP/QUIC 6 条件矩阵
  （各 36+12）和 opt7 小矩阵（18+6），16 小时后台矩阵共 183 measured +
  61 warmup 全部 `rc=0`/size/SHA 通过（§7.17）。50GE WAN 默认与调优、
  LAN 基线/优化后回归已覆盖双向/扩展扫描、TCP/QUIC/`auto`；尚未完成
  50GE NVMe 存储到存储（当前节点无本地 NVMe，独立 NVMe 单机路径最小
  验证见 §7.6）和 10GE 扩展/反向/老内核矩阵；2026-12-25 50GE 最小回归
  与 commit 流水线真实磁盘验证已完成（§7.20）。
- **2026-12-24 后续工作候选与 16 小时后台矩阵（已完成）**：后续候选按
  三类记录于
  [m9-high-bandwidth-plan.md](m9-high-bandwidth-plan.md) §5：独立实验
  （opt7 QUIC N8 inflight=4、两端 UDP buffer 128 MiB、TCP P32+BUF32
  稳态等）、产品功能（可配置 QUIC 流控窗口、C2 `O_DIRECT` 写路径
  产品化、commit 流水线）和平台矩阵（50GE WAN 6 条件正式矩阵、50GE
  LAN 全量回归、10GE 扩展矩阵）。16 小时后台矩阵于 2026-12-24T06:35Z
  启动、16:40Z 完成，Phases A1/A2/B1/B2/C/D 共 183 measured + 61 warmup
  全部通过，raw 已归档到
  `experiments/results/m9-hb-50ge-wan-16h-20261224/` 并核对 SHA-256；
  结论见 §7.17。要点：调优 TCP P16+BUF32 6 条件 884.7–2643.9 MiB/s
  （默认 TCP 12.5–16.4×），调优 QUIC N8+I2 578.4–1358.7 MiB/s（默认
  QUIC 5.3–7.7×），TCP 领先 1.53–1.93×；QUIC inflight=4/UDP 128 MiB
  无吞吐收益；默认 `auto` 全部选 TCP+BBR，默认 QUIC N1 在 6 个 WAN
  条件均高于默认 TCP P8；D LAN 回归 TCP REV/P8 提升，但 QUIC N8/N16
  相对旧二进制下降 8.7%/12.6%、TCP P32 -6.0%，需要 A/B 复核。
- **2026-12-25 最小验证执行结果（P1/P1B/P2 与 P3 文档，已完成）**：
  1. **P1 回归归因（已完成）**：用旧二进制 `a018e949...`（12-18 基线）
     与当前二进制 `24a7ba4a...` 在 50GE LAN 做同轮 A/B：P1 为 16 GiB
     三 case（QUIC N8/N16、TCP P32，warmup 1 + repeat 2），P1B 为
     32 GiB 仅 QUIC N8/N16（warmup 1 + measured 1），全部
     `rc=0`/size/SHA 通过。new/old 差异为 P1 -1.5%/-3.9%/+0.4%、
     P1B -1.5%/+0.8%，未复现 D 的 -8.7%/-12.6%，当前默认路径无代码
     回归，无需修改产品代码；本会话两臂 QUIC 绝对吞吐降至约
     1.24–1.37 GiB/s 属会话/节点状态差异（§7.18）。
  2. **P2 QUIC 窗口有界实验（已完成，负结果）**：仓库外原型通过
     `QSYNC_QUIC_WINDOW_MIB` 对比 32/8/32、64/16/64、128/32/128 MiB
     （100ms/0.01%/50gbit、16 GiB、N8 P32 inflight=2），measured 中位数
     1294.4/1176.1/1171.3 MiB/s，64/128 相对 32 为 -9.1%/-9.5%，
     内存与 UDP rcvbuf 错误增加；窗口增大无收益，冻结 QUIC 调参，
     不新增 `--quic-window`，不改默认窗口，推荐
     `--quic-connections 8` + `parallel=32` + `--inflight-chunks 2`，
     不再继续 inflight/UDP buffer 探索。
  3. **P3 产品与文档收敛（文档部分已完成）**：用户指南已写入显式
     高 BDP 用法（TCP `parallel=16` + `--tcp-socket-buffer 32MiB`；
     QUIC `--quic-connections 8` + `parallel=32` + `--inflight-chunks 2`），
     默认值/`auto` 不变；后续通用产品功能按优先级评估 C2 `O_DIRECT`
     写路径产品化（已完成，见第 5 条）及 commit 流水线在真实磁盘上的
     验证（已完成，见第 6 条）。
  4. **暂不启动**：50GE NVMe 存储到存储（无本地 NVMe）、200GE（无环境）、
     10GE 扩展/反向/老内核补全矩阵（补全性，优先级次之）；不改默认值、
     不把 50GE 环境参数写死到产品默认路径。
  5. **C2 写路径产品化（已完成）**：C2 同 inode 对齐 `O_DIRECT` 从
     `QSYNC_WRITE_MODE=c2` 原型升级为显式 `--write-mode buffered|direct`
     （默认 buffered）；`send --write-mode direct` 透传一次性 server，
     常驻 server 在启动时固定且 `send --server-socket` 拒绝非默认值；
     移除 `QSYNC_WRITE_MODE` 环境变量和 C1 单写者原型，协议/meta/
     checkpoint/续传语义和默认值不变；fmt/clippy/workspace 测试
     （217 项）通过，NVMe 产品化小验证全部通过（XFS +229.7%–248.1%、
     ext4 +179.1%–206.4%，tmpfs 回退且 -0.0%），见 §7.19，raw 归档
     `experiments/results/m9-nvme-c2-product-20261225/`。
  6. **50GE 最小回归与 commit 流水线 NVMe 真实磁盘 A/B（已完成，§7.20）**：
     当前二进制 5/5 measured 通过（LAN 默认 TCP 3191.0、LAN 调优 QUIC
     1244.6、LAN 调优 TCP P16+BUF32 direct 回退 2846.6、WAN 调优 TCP
     2669.7、WAN 调优 QUIC 1363.4 MiB/s），WAN 与 16h 基线一致，
     tmpfs direct 回退日志与告警验证通过（`lan-direct` phase 因 ANSI
     匹配误标失败，非传输失败）；独立 NVMe 8 GiB A/B（current vs 同一
     HEAD 无流水线对照）显示 commit 流水线在 buffered 模式有明确收益
     （XFS +35.3%、ext4 +12.6%），direct 模式基本无差异（0.0%/+0.7%），
     保留当前流水线、不改默认值。下一步不再启动新优化方向；仅保留
     10GE 扩展/反向/老内核补全矩阵等补全性矩阵（环境允许时）和
     环境受限项（50GE NVMe 存储到存储、200GE），详见
     [m9-high-bandwidth-plan.md](m9-high-bandwidth-plan.md) §5。
- **2026-12-22 接收端写路径 Phase 0 微基准**：在独立 NVMe 节点完成
  同 inode O_DIRECT、分片写入/`fdatasync` 与合并微基准（§7.7）。同 inode
  `O_DIRECT` 在 T1–T16 约 6.7–7.0 GiB/s，达到独立文件 direct 的约
  6.6–7.2 GiB/s 水平；16 MiB checkpoint `fdatasync` 中位 0.04 ms（XFS）/
  0.13 ms（ext4）；tmpfs `open(O_DIRECT)` 返回 EINVAL，需要回退。
  Phase 0 判定 C2（同 inode 对齐直接 I/O）优先进入 Phase 1 原型，C3
  （分片暂存+合并）保留为回退候选；尚未修改产品代码、协议、meta 或
  默认值，Phase 1 待评审启动。raw 见
  `experiments/results/m9-write-path-phase0-20261222/`。
- **2026-12-23 C1 单写者/写合并 50GE tmpfs A/B**：同一二进制对比
  buffered 与 `QSYNC_WRITE_MODE=c1`，32 GiB tmpfs、P4/P8/P16/P32 正向
  + REV P8、repeat 3（§7.8）。两臂全部 `rc=0`/size/SHA 通过，但 C1
  中位数相对 buffered 回退 38.7%–46.7%（正向 1592–1853 vs
  2598–3328 MiB/s，REV P8 1259 vs 2362 MiB/s）；接收端 P16/P32
  sys CPU 下降但 user CPU 上升、吞吐不随并行度扩展。判定 C1 不进入
  默认路径、不优先调优，保留 opt-in 原型；C2 仍为 Phase 1 优先候选。
  raw 见 `experiments/results/m9-hb-50ge-c1-20261223/`。
- **2026-12-23 C2 同 inode 对齐 O_DIRECT 原型 A/B**：同一静态 musl
  二进制对比默认 buffered 与 `QSYNC_WRITE_MODE=c2`，8 GiB loopback、
  warmup 1 + measured 3（§7.9）。NVMe/XFS 的 P4/P8/P16 由
  1703.8/1822.4/1748.6 升至 6418.0/6962.7/6846.5 MiB/s
  （+276.7%/+282.0%/+291.5%），P1 1147.2→1150.6 基本不变；
  NVMe/ext4 由 1204.8/1223.2/1123.8 升至 3365.3/3353.1/3350.4 MiB/s
  （+179.3%/+174.1%/+198.1%）；接收端 sys CPU P16 由 67.60/102.68 s
  降至 2.26/3.51 s，server RSS 增加约 parallel×1 MiB；XFS/ext4
  `kill -9` 续传（跳过已提交 112/59 chunks）、SHA、无 sidecar 和 direct
  fd 均通过。50GE tmpfs 8 GiB 回归自动回退 C0，四测点与 buffered 差异
  -0.3%–+1.2%。判定 C2 原型在已测 NVMe 环境显著正收益且无跨环境可见
  回退，但慢盘/网络文件系统上接受 `O_DIRECT` 却更慢的风险尚未覆盖；
  默认仍 buffered，仅保留 `QSYNC_WRITE_MODE=c2` opt-in，默认化及
  C1/C3 去留待决策。raw 见 `experiments/results/m9-nvme-c2-20261223/`、
  `experiments/results/m9-nvme-c2-ext4-20261223/` 和
  `experiments/results/m9-hb-50ge-c2-regress-20261223/`。
- **2026-12-23 C2 原型产品代码改动（工作区未提交）**：
  `crates/qsync-core/src/fileio.rs` 新增对齐缓冲、`O_DIRECT` open/写
  辅助和 unsupported 错误分类；`receiver.rs` 新增
  `ReceiverWriteMode::Direct`、同 inode direct fd、worker 1 MiB 对齐
  缓冲、尾块/不支持回退和降级重试；`resource.rs` 新增
  `direct_io_overhead`；`server.rs` 新增 `QSYNC_WRITE_MODE=c2` 与额外
  内存预算检查；`transfer_loopback.rs` 扩展 Direct 多连接/尾块、幂等、
  续传和 tmpfs 回退测试。`cargo fmt --all -- --check`、clippy
  `-D warnings`、`cargo test --workspace`（215 测试）通过；默认值、
  协议和 meta 未改。
- **2026-12-22 产品代码改动**：
  - `crates/qsync-core/src/fileio.rs` + `receiver.rs`：实验中曾加入预分配
    `.part` 的 mmap 写路径；该改动只对 tmpfs/高速页缓存有收益，ext4
    目标回退 6–9%，且未验证 NVMe。2026-12-22 随后移除 mmap 写路径，
    恢复默认 `pwrite`，不做 tmpfs/ramfs 专项门控。
  - `crates/qsync/src/flow_balance.rs` + `client/transport.rs`：直连 TCP 多连接
    自动侦测 Linux bond，并在源端口可影响哈希时用源端口均衡 slave；
    `layer2+3`/`layer2` 等策略及非适用环境自动回退。32 GiB tmpfs 下
    各并行度 slave 占比稳定约 50/50，P16 中位 5234.2 MiB/s、REV-P8
    提升 26.4%。协议、默认并行度和 `auto` 策略未改。
  - `crates/qsync/src/flow_balance.rs`：补充最小安全回退单测
    （2026-12-22），将 bond 检测/探测决策和单连接尝试拆成可注入私有
    函数，覆盖单连接、无 bond、不可均衡策略、探测失败/无 slave 变化、
    源端口冲突回退 ephemeral 连接及连接失败返回 `Failed`；生产路径
    行为、策略和默认值不变，不扩展 LAG 策略。
  - `crates/qsync-core/src/transfer/receiver.rs`：通用 commit 等待流水线
    原型（2026-12-22）。worker 完成 chunk 后登记 pending（含所属连接）
    并继续读取下一 chunk，commit coordinator 在 `fdatasync → bitmap →
    meta` 持久化后通过共享 writer 发送 `ACK_COMMIT`；帧格式、控制协议、
    默认 checkpoint 和 ACK 持久性顺序不变。新增 loopback 测试覆盖
    `inflight=1` 解除阻塞、`inflight=2` 多 chunk 流水线和 ACK 前 meta
    持久化；尚未做 50GE/NVMe 性能复测。
  - 当前节点存储仅约 0.4–0.6 GB/s 写，50GE 存储到存储实验需切换本地
    NVMe；现有 tmpfs 结果只用于网络/内存路径与通用传输层优化验证。
- **50GE 环境专项暂不启动（2026-12-22）**：按通用工具功能和正确性优先
  原则，以下实验/优化暂不启动，等环境或硬件可用且需求明确后再评估：
  50GE 优化后完整 LAN 复测矩阵与脚本、50GE WAN qdisc/GSO/PHY 决策及
  正式矩阵、NVMe 存储到存储矩阵、checkpoint 16/64 MiB 交错重复及环境
  调参、bond/LAG 策略扩展/交换机核对/反向 TCP 环境复测、多应用/多常驻
  server 并发实验、QUIC N=16 环境调参；mmap 的 tmpfs/ramfs 门控已取消。
  不依赖 50GE 的通用项：commit 等待与下一 chunk 重叠的通用流水线原型
  已实现（2026-12-22，仅 loopback 测试，未做 50GE 实测）；常规磁盘
  `pwrite` 路径的正确性/续传/提交不变量回归另行准备。
  原 50GE LAN 后续优先项保留为历史评估清单，不再作为当前启动项。
  2026-12-24 16 小时矩阵已补齐 WAN 正式矩阵与 LAN 全量回归（§7.17）；
  NVMe 存储到存储、10GE 扩展等仍按上述边界暂不启动。
- **50GE WAN 暂不启动**：2026-12-21 接收端诊断在源端口均衡流 +
  UDP GRO 下达到 47.0Gbps（约 48.4Gbps wire、约 97% 50GE）、0–0.002%
  丢包，接收端可行性已通过；但该基线使用的是诊断工具（UDP_GRO +
  源端口均衡），qsync 产品路径的 50G 接收仍需单独验证。txdiag 已将
  原“qdisc 外发送侧/链路突发丢包”定位为 A 端 bond slave 叶子
  `fq_codel` 的 CoDel AQM 丢弃（`bigfq` limit/memory 增大无效；
  `aqmoff` target 50ms/interval 500ms 或 `pfifo` 叶子可消除），A
  mlx5 TX 驱动无丢弃；关闭 A 叶子 AQM 后剩余约 0.025–0.029% 为 netem
  0.01% 的 GSO 46 分段丢包 + B 端 NIC `rx_discards_phy`
  （0.014–0.019%，baseline 0.037–0.076%）。2026-12-24 已补齐 50GE WAN
  仿真基线（§7.10）并完成 qsync 产品路径烟测（§7.11），随后启动 6 条件
  正式矩阵，但该矩阵按计划中止并保留 partial raw（§7.12）；2026-12-24
  16 小时矩阵随后补齐默认与调优 WAN 正式矩阵（§7.17），本句为当时阶段
  状态。
- **2026-12-24 50GE WAN 仿真基线（leaf/PHY 诊断 + 6 条件）**：使用既有
  UDP GSO 诊断收发器（非 qsync），完成 7 个 leaf 试例、9 个 PHY/ring
  试例和 13 个 6 条件试例（§7.10）。`pfifo`/`aqmoff` 叶子丢弃为 0，
  默认 `fq_codel` 有 AQM 丢弃；B 端 ring 8192 严重恶化、保持 1024；
  预热后 baseline 为 0/0/164 帧；6 条件均可运行，总丢包约为 netem 注入
  + B 端约 0.003%–0.018% PHY 底噪，残差 0 到 -184 分段，GSO 粒度
  max gap 46/92/138。PHY 底噪和 GSO 粒度作为环境限制单列，不继续做
  NIC 专项调参；下一步 qsync 产品路径 50GE WAN 烟测。raw 见
  `experiments/results/m9-hb-50ge-wan-sim-20261224/`。
- **2026-12-24 50GE WAN qsync 烟测与正式矩阵中止**：使用静态 musl
  qsync 0.3.0 在同一 `100ms + 0.01% + 50gbit` 条件下完成 1 GiB 与
  32 GiB 烟测（§7.11），均 `rc=0`、size/SHA 通过，`auto` 选择 TCP+BBR，
  32 GiB 为 `205.7 MiB/s`、两 slave 约 50/50，测试后 qdisc/bond 恢复。
  随后启动 `experiments/configs/m9-hb-50ge-wan.json` 正式前向矩阵（6 条件
  × `tcp`/`quic`/`auto`，warmup 1 + measured 3，32 GiB，默认
  `parallel=8`、`quic_connections=1`、常驻 `both` server）；矩阵于
  2026-12-24T04:25Z 按计划中止，完成 18/18 warmup 和 20/54 measured，
  partial raw 见
  `experiments/results/m9-hb-50ge-wan-formal-partial-20261224/`，烟测
  raw 见 `experiments/results/m9-hb-50ge-wan-smoke-20261224/`；转入单轮
  优化探索（§7.12）。
- **2026-12-24 50GE WAN 单轮优化探索 round 1/2**：在 `100ms/0.01%/
  50gbit`、8 GiB 单次条件下，round 1 测得 TCP P16/P32 为 398.0/772.9
  MiB/s（默认 P8 205.1，接近线性）、QUIC N2/N4/N8 为
  486.0/777.7/908.9 MiB/s（N4 后次线性、bond 分布偏斜、UDP 错误 0）；
  round 2 临时将两端 `tcp_wmem/tcp_rmem` 最大值提高到 32 MiB，TCP P8/
  P16 提升至 1058.3/1835.1 MiB/s（约为默认同 P 的 5.16×/4.61×），
  两 slave 50/50、CPU 低，确认默认 TCP socket buffer 上限为主要限制；
  测试后 sysctl/bond/qdisc 全部恢复。raw 见
  `experiments/results/m9-hb-50ge-wan-opt1-20261224/`、
  `...-opt2-20261224/`，详见 §7.12；随后实现可选
  `--tcp-socket-buffer`（默认未启用），见 §7.13。
- **2026-12-24 通用 TCP socket buffer 选项与 50GE WAN 产品路径小覆盖**：
  实现 `--tcp-socket-buffer`（默认未启用，保持 OS 自动调优；一次性 server
  由 send 透传，常驻 server 接收侧由启动参数固定；内核截断/失败告警；
  218 项 workspace 测试、fmt/clippy、静态 musl 构建通过）；用新二进制在
  `100/200ms × 0.01%/0.1%/1%`、8 GiB 单次、P16+BUF32 完成小覆盖：P16
  为 2086.8/1906.7/1423.1/1200.4/1066.8/778.5 MiB/s（默认 P8 为
  205.1/190.7/131.0/97.3/86.6/57.5），P8+BUF32 在 0.01% 为
  1458.2/741.2 MiB/s；全部 rc=0/size/SHA 通过，系统
  `tcp_wmem/tcp_rmem` 保持默认。raw 见
  `experiments/results/m9-hb-50ge-wan-opt3-20261224/`、
  `...-opt4-20261224/`，详见 §7.13–§7.14。
- **2026-12-24 50GE WAN QUIC 32 GiB 稳态探索（round 5）**：`100ms/
  0.01%/50gbit`、32 GiB 单次，QUIC N4/N8（`parallel=32`，默认
  chunk 8 MiB/inflight 1/UDP buffer 64 MiB）分别 988.2/1110.0 MiB/s
  （传输段 33.160/29.520 s，全部 rc=0/size/SHA 通过）；N4 相对 8 GiB
  短跑 +27.1%、N8 +22.1%，但 N8 相对 N4 仅 +12.3%，扩展次线性；CPU
  约 3–3.8 核未饱和，UDP 错误 0，N4 slave 50/50、N8 62.6/37.4，总吞吐
  约 9 Gbps 未接近 25G slave 上限。下一步优先用现有 `--inflight-chunks 2`
  验证每 stream `inflight=1` 等待 ACK 的影响（N4/N8 32 GiB 单次），仍
  平台化再评估 N16/UDP buffer/窗口原型；默认值不变。raw 见
  `experiments/results/m9-hb-50ge-wan-opt5-20261224/`，详见 §7.15。
- **2026-12-24 50GE WAN QUIC inflight=2 探索（round 6）**：同条件、32 GiB
  单次，N4/N8 加 `--inflight-chunks 2`：N4 977.6（与 opt5 988.2 持平）、
  N8 1346.9 MiB/s（相对 opt5 1110.0 +21.3%，传输段 29.520→24.328 s），
  全部 rc=0/size/SHA 通过。与每连接 32 MiB 窗口模型一致：N4 8 streams/
  conn 已填窗，N8 4 streams/conn 在 inflight=2 后才填窗；N8 仍约为
  窗口上限 2560 MiB/s 的 53%。代价是 N8 sender/recv CPU 480.1%/696.5%
  （约 7 核 recv）、RSS 357.8/409.7 MiB、recv UDP rcvbuf 错误 2345
  （N4 24）；slave N4 25.3/74.7、N8 62.4/37.6。下一步可选 N8 inflight=4
  或两端 QUIC UDP buffer 128 MiB 小探索，随后收敛 QUIC 调参并转向稳态
  验证/正式矩阵或窗口实现评估；默认值不变。raw 见
  `experiments/results/m9-hb-50ge-wan-opt6-20261224/`，详见 §7.16。
- **200GE 未启动**；10GE 扩展扫描（QUIC N=4/8、TCP parallel=8/32）仍待
  补做。
- 相关入口：`experiments/configs/m9-hb-50ge.json`、
  `experiments/scripts/run_m9_hb.py`、计划
  [m9-high-bandwidth-plan.md](m9-high-bandwidth-plan.md)；10GE 基线见
  [m9-hb-10ge.md](m9-hb-10ge.md)、常驻对照见
  [m9-hb-10ge-persistent.md](m9-hb-10ge-persistent.md)。

## 9. Raw-data integrity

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
- 发送侧突发丢包定位（txdiag）：`experiments/results/m9-hb-50ge-txdiag-20261221/`
  包含 `summary.md`、`results_txdiag.json`/`run.log`（baseline、
  delay_loss r1/r2、delay_only、bigfq）、`results_txdiag_followup.json`/
  `run_followup.log`（baseline_r2、aqmoff、pfifo）、`txdiag_snapshot.py`、
  `run_txdiag.py`。所有试例结果和逐项账目在 `summary.md` 汇总；叶子
  qdisc 临时替换后已通过 `tc qdisc del ... root` 恢复默认 mq/fq_codel
  并校验。
- 2026-12-22 性能/写路径/checkpoint 阶段：`m9-hb-50ge-perfdiag-20261221/`
  （基线 18/18 正式 `rc=0`、size 通过、run1 SHA 通过）、
  `m9-hb-50ge-perfdiag-20261221-prof/`（8 个 profiling case，warmup 1 +
  measured 2，全部 `rc=0`/size 通过、run1 SHA 通过）、
  `m9-hb-50ge-perfbench-20261222/`（两端各 47 项微基准结果 CSV/日志）、
  `m9-hb-50ge-diskopt-20261222/` 与 `m9-hb-50ge-diskopt2-20261222/`
  （含各队列 `out/results.csv`、`results.jsonl`、`env.json`、逐 run
  logs、config 和总日志；各 measured run `rc=0`/size 通过，run1 SHA
  通过）。临时目标文件和测试目录已清理，源文件保留供复用。
- 2026-12-22 bond 流均衡阶段：`m9-hb-50ge-balance-20261222/baseline/` 与
  `balanced/` 各包含 `out/results.csv`、`out/results.jsonl`、`out/env.json`、
  `out/logs/`、`config.json`、`run.log`、`status.json`；两臂均 21/21
  measured + 5 warmup、`rc=0`/size 通过、run1 SHA 通过；测试期
  `layer3+4`，结束后两端恢复 `layer2`，无残留 qsync 进程。均衡实验的
  源/目标在 `/dev/shm`，测试后目标文件由 runner 删除，源文件保留。
- 2026-12-22 写路径 Phase 0 阶段：`experiments/results/m9-write-path-phase0-20261222/`
  包含全部微基准 CSV（direct probe/scaling、commit、shard mapping/write/sync、
  merge xfs8/xfs tail/ext4/tmpfs、build）、`queue_status.txt`、sanitized
  `env.txt`、`raw_notes.md`、`scripts/` 下的 C 微基准源和 runner，以及
  `/dev/shm` 清理前后记录（最终为空）。首次队列 tmpfs 步骤因临时父目录
  被清理失败，已用修正脚本重跑 `fail=0`；有效 tmpfs 结果取重跑文件。
- 2026-12-23 写路径 C1 A/B 阶段：`experiments/results/m9-hb-50ge-c1-20261223/`
  包含 `buffered/`、`c1/`（各含 `config.json`、`out/results.csv`、
  `out/results.jsonl`、`out/env.json`、`out/logs/`、`out/status.json`）、
  `overall.log`、`overall-status.json`、`orchestrate.sh`、`run_m9_hb.py`；
  两臂各 15/15 measured + 5 warmup，全部 `rc=0`、`size_ok=true`、
  run1 SHA-256 通过；测试后两端 bond 恢复 `layer2`，`rmem_max/wmem_max`
  恢复 `212992`，TCP CC 恢复 `cubic`，测试目录
  `/dev/shm/qsync-perfdiag` 已清理（原有 `/dev/shm/testfile` 等保留），
  无残留 qsync 进程。
- 2026-12-23 写路径 C2 NVMe A/B 阶段：`experiments/results/m9-nvme-c2-20261223/`
  （XFS）和 `experiments/results/m9-nvme-c2-ext4-20261223/`（ext4）各包含
  `results/` 下的 `results.csv`、`results.jsonl`、`env.json`、
  `status.json`、`resume.json`、`logs/`，以及 `bin/` 下的 runner 脚本和
  wrapper、`runner.out`；XFS 为 8 warmup + 24 measured，ext4 为
  6 warmup + 18 measured，全部 `rc=0`、`size_ok=true`、无 sidecar，
  measured run1 SHA-256 全部通过（XFS 8/8、ext4 6/6）；`resume.json`
  记录 C2 `kill -9` 后续传的 size/SHA/无 sidecar/direct fd 结果。自建
  测试目录已清理，`/dev/shm` 最终为空，无残留 qsync 进程。
- 2026-12-23 写路径 C2 50GE tmpfs 回退回归阶段：
  `experiments/results/m9-hb-50ge-c2-regress-20261223/` 包含
  `buffered/`、`c2/`（各含 `config.json`、`out/results.csv`、
  `out/results.jsonl`、`out/env.json`、`out/logs/`、`out/status.json`）、
  `overall.log`、`overall-status.json`、`orchestrate.sh`、`run_m9_hb.py`；
  两臂各 4 warmup + 12 measured，全部 `rc=0`、`size_ok=true`、无
  sidecar，run1 SHA-256 全部通过；测试期 bond `layer3+4`，结束后两端
  恢复 `layer2`，`rmem_max/wmem_max` 恢复 `212992`，TCP CC 恢复
  `cubic`；自建 `/dev/shm/qsync-c2r` 及测试目录已清理（节点原有
  `/dev/shm` 文件保留），无残留 qsync 进程。
- 2026-12-24 50GE WAN 仿真基线阶段：
  `experiments/results/m9-hb-50ge-wan-sim-20261224/` 包含
  `leaf_check/`（`results_leaf_check.json`、`run.log`、runner，7/7
  `ok=true`）、`phy_probe/`（`results_phy_probe.json`、
  `run_phy_probe.log`、runner，9/9 `ok=true`）、`sim_matrix/`
  （`results_sim_matrix.json`、`run_sim_matrix.log`、runner，13/13
  `ok=true`）、`tools/`（快照/汇总脚本和诊断收发器 C 源码）和
  `raw_notes.md`；归档结果与远端本地校验一致。测试后 bond policy、
  sysctl、qdisc/filter、B 端 ring 均恢复，无残留 `gsosend2`/`gsorecv3`
  进程，节点原有 `/dev/shm` 文件未触碰。
- 2026-12-24 50GE WAN qsync 烟测阶段：
  `experiments/results/m9-hb-50ge-wan-smoke-20261224/` 包含 `out_1g/`、
  `out_32g/`（`results.jsonl`、`results.csv`、`env.json`、`status.json`、
  `logs/`）、`overall.log`、`overall-status.json`、`orchestrate.sh`、
  `set_leaf_pfifo.py`、`config.json`、`run_m9_hb_wan.py`、`deploy_smoke.sh`
  和 `raw_notes.md`；两阶段 `rc=0`、size/SHA 通过，结果文件与远端
  SHA-256 一致；`overall.log` 记录 leaf 恢复默认 `mq/fq_codel`，两端
  bond 恢复 `layer2`，ring 保持 1024，无残留 qsync 进程；烟测自建
  `/dev/shm/m9-hb-50ge-wan-smoke` 已清理，节点原有 `/dev/shm` 文件保留。
- 2026-12-24 50GE WAN 正式矩阵部分 raw：
  `experiments/results/m9-hb-50ge-wan-formal-partial-20261224/` 包含
  `out/`（`results.jsonl` 20 行、`results.csv`、`env.json`、`status.json`、
  `logs/` 38 个 `.log` + 76 个 `.metrics`）、`overall.log`、
  `overall-status.json`、`config.json`、`orchestrate.sh`、
  `set_leaf_pfifo.py`、`run_m9_hb.py` 和 `raw_notes.md`；20 行 measured
  全部 `rc=0`、`size_ok=true`、`sha_ok=true`，结果文件 SHA-256 与远端
  一致；`overall.log` 记录 leaf 恢复默认 `mq/fq_codel`，复核 A/B bond
  恢复 `layer2`、sysctl 恢复 `212992`/`cubic`、ring 1024、无残留进程；
  中断时进行中的 D100-P001 `auto` run 2 未写入结果行。
- 2026-12-24 单轮优化 round 1：`experiments/results/m9-hb-50ge-wan-opt1-20261224/`
  包含 `out/`（5 行 measured、`env.json`、`status.json`、逐 run 日志和
  metrics）、`overall.log`、`overall-status.json`、`config.json`、
  `orchestrate.sh`、`set_leaf_pfifo.py`、`run_m9_hb.py` 和
  `raw_notes.md`；5/5 `rc=0`/size/SHA 通过，结果文件与远端 SHA-256
  一致；`overall.log` 记录 bond 恢复 `layer2`、leaf 恢复 `mq/fq_codel`。
- 2026-12-24 单轮优化 round 2（TCP buffer 诊断）：
  `experiments/results/m9-hb-50ge-wan-opt2-20261224/` 包含同结构 raw
  （2 行 measured、逐 run 日志/metrics、`raw_notes.md`）；2/2
  `rc=0`/size/SHA 通过；`overall.log` 记录两端 `tcp_wmem/tcp_rmem`
  恢复默认、bond 恢复 `layer2`、leaf 恢复 `mq/fq_codel`，结果文件与
  远端 SHA-256 一致。
- 2026-12-24 单轮优化 round 3（产品路径 `--tcp-socket-buffer 32MiB`，
  100/200ms × 0.01%）：
  `experiments/results/m9-hb-50ge-wan-opt3-20261224/` 包含 `out/`（4 行
  measured、逐 run 日志/metrics）、`overall.log`、`overall-status.json`、
  `config.json`、`orchestrate.sh`、`set_leaf_pfifo.py`、`run_m9_hb.py`
  和 `raw_notes.md`；4/4 `rc=0`/size/SHA 通过，结果文件与远端 SHA-256
  一致；`overall.log` 记录 bond/leaf 恢复。
- 2026-12-24 单轮优化 round 4（产品路径 `--tcp-socket-buffer 32MiB`，
  100/200ms × 0.1%/1%）：
  `experiments/results/m9-hb-50ge-wan-opt4-20261224/` 包含同结构 raw
  （4 行 measured、逐 run 日志/metrics、`raw_notes.md`）；4/4
  `rc=0`/size/SHA 通过；`overall.log` 记录 bond/leaf 恢复；结果文件与
  远端 SHA-256 一致。
- 2026-12-24 单轮优化 round 5（QUIC 32 GiB 稳态 N4/N8）：
  `experiments/results/m9-hb-50ge-wan-opt5-20261224/` 包含 `out/`
  （2 行 measured、逐 run 日志/metrics）、`overall.log`、
  `overall-status.json`、`config.json`、`orchestrate.sh`、
  `set_leaf_pfifo.py`、`run_m9_hb.py` 和 `raw_notes.md`；2/2
  `rc=0`/size/SHA 通过，结果文件与远端 SHA-256 一致（`results.jsonl`
  `809223fd...`）；`overall.log` 记录 bond 恢复 `layer2`、leaf 恢复
  `mq/fq_codel`，复核 A/B sysctl 默认、TCP CC `cubic`、ring 1024、
  无残留进程；自建 `/dev/shm/m9-hb-50ge-wan-opt5` 已清理，节点原有
  `/dev/shm/testfile*` 保留。
- 2026-12-24 单轮优化 round 6（QUIC inflight=2 N4/N8）：
  `experiments/results/m9-hb-50ge-wan-opt6-20261224/` 包含 `out/`
  （2 行 measured、逐 run 日志/metrics）、`overall.log`、
  `overall-status.json`、`config.json`、`orchestrate.sh`、
  `set_leaf_pfifo.py`、`run_m9_hb.py` 和 `raw_notes.md`；2/2
  `rc=0`/size/SHA 通过，结果文件与远端 SHA-256 一致（`results.jsonl`
  `51dee99e...`）；`overall.log` 记录 bond 恢复 `layer2`、leaf 恢复
  `mq/fq_codel`，复核 A/B sysctl 默认、TCP CC `cubic`、ring 1024、
  无残留进程；自建 `/dev/shm/m9-hb-50ge-wan-opt6` 已清理，节点原有
  `/dev/shm/testfile*` 保留。
- 2026-12-24 16 小时后台矩阵：
  `experiments/results/m9-hb-50ge-wan-16h-20261224/` 包含六阶段
  `out/{A1,A2,B1,B2,C,D}/`（`results.jsonl`、`results.csv`、`env.json`、
  `status.json`、`logs/`）、`config-A1.json`…`config-D.json`、
  `orchestrate-16h.sh`、`run_m9_hb.py`、`set_leaf_pfifo.py`、
  `overall.log`、`overall-status.json`、`raw_notes.md` 和
  `SHA256SUMS`；六阶段状态均 `finished`、`rc=0`，合计 183 行 measured
  （A1 12、A2 6、B1 36、B2 36、C 54、D 39）全部 `rc=0`、
  `size_ok=true`、`sha_ok=true`，61 行 warmup 全部 `rc=0`、
  `size_ok=true`；本地归档与远端 SHA-256 一致。`overall.log` 记录各阶段
  bond 恢复 `layer2`、D 前 leaf 恢复 `mq/fq_codel`；复核 A/B
  `xmit_hash_policy=layer2`、bond0 `noqueue`、两 slave `mq` +
  63×`fq_codel`、`rmem_max/wmem_max=212992`、TCP CC `cubic`、
  `tcp_wmem/tcp_rmem` 默认；无残留 `qsync-wan`/`run_m9_hb`/
  `orchestrate-16h` 进程；自建 `/dev/shm/m9-hb-50ge-wan-16h` 已清理，
  节点原有 `/dev/shm` 文件保留。
- 2026-12-25 P1 LAN 回归最小 A/B：
  `experiments/results/m9-hb-50ge-p1-lan-ab-20261225/` 包含 `out/old/`、
  `out/new/`（各 `results.jsonl`、`results.csv`、`env.json`、`status.json`、
  `logs/`）、`config-old.json`、`config-new.json`、`orchestrate-p1.sh`、
  `run_m9_hb.py`、`overall.log`、`overall-status.json`、`launcher.log`、
  `raw_notes.md` 和 `SHA256SUMS`；两臂各 1 warmup + 2 measured，合计
  6 次 measured 全部 `rc=0`、`size_ok=true`、`sha_ok=true`；本地归档与
  远端 SHA-256 一致；测试后 bond 恢复 `layer2`，无残留进程，自建
  `/dev/shm/m9-hb-50ge-wan-p1` 已清理，节点原有 `/dev/shm` 文件保留。
- 2026-12-25 P1B LAN 32 GiB 最小确认：
  `experiments/results/m9-hb-50ge-p1b-lan-32g-ab-20261225/` 包含
  `out/old/`、`out/new/` 及 config/orchestrate/runner/log/raw_notes/
  `SHA256SUMS`；两臂各 1 warmup + 1 measured，4 次 measured 全部
  `rc=0`、`size_ok=true`、`sha_ok=true`；本地归档与远端 SHA-256 一致；
  测试后 bond 恢复 `layer2`，无残留进程，自建
  `/dev/shm/m9-hb-50ge-wan-p1b` 已清理。
- 2026-12-25 P2 QUIC 流控窗口原型：
  `experiments/results/m9-hb-50ge-p2-quic-window-20261225/` 包含
  `out/win32/`、`out/win64/`、`out/win128/`（各 `results.jsonl`、
  `results.csv`、`env.json`、`status.json`、`logs/`）、
  `config-win32/64/128.json`、`qsync-win32/64/128`、`orchestrate-p2.sh`、
  `run_m9_hb.py`、`set_leaf_pfifo.py`、`overall.log`、
  `overall-status.json`、`launcher.log`、`raw_notes.md` 和
  `SHA256SUMS`；三臂各 1 warmup + 2 measured，6 次 measured 全部
  `rc=0`、`size_ok=true`、`sha_ok=true`；本地归档与远端 SHA-256 一致
  （原型二进制 SHA-256 `01f10350...`）；`overall.log` 记录 A leaf 恢复
  默认 `mq/fq_codel`、两端 bond 恢复 `layer2`；复核 A/B
  `rmem_max/wmem_max=212992`、TCP CC `cubic`、`tcp_wmem/tcp_rmem`
  默认，无残留 `qsync-proto`/`run_m9_hb`/`orchestrate-p2` 进程；自建
  `/dev/shm/m9-hb-50ge-wan-p2` 已清理，节点原有 `/dev/shm` 文件保留；
  远端 raw 目录保留。
- 2026-12-25 C2 写路径产品化（`--write-mode`）NVMe/tmpfs 验证：
  `experiments/results/m9-nvme-c2-product-20261225/` 包含 `xfs/`、
  `ext4/`、`tmpfs/`（各 `results/results.csv`、`results.jsonl`、
  `env.json`、`status.json`、`smoke.json`、`logs/`；`xfs`/`ext4` 另有
  `resume.json`）、`bin/`、`logs/`、`overall.log`、`overall-status.json`、
  `raw_notes.md` 和 `SHA256SUMS`；合计 56 行（42 measured + 14 warmup）
  全部 `rc=0`、`size_ok=true`、无 sidecar，14 个 measured run1
  `sha_ok=true`；常驻 server 启动参数转发/无 `QSYNC_WRITE_MODE` 检查、
  一次性 direct smoke（XFS/ext4 direct、tmpfs 回退告警）、
  `send --server-socket --write-mode direct` 拒绝检查（rc=2）和
  XFS/ext4 P8 `kill -9` 续传全部通过；本地归档与远端 SHA-256 一致；
  自建 tmpfs 目录和远端临时目录已清理，`/dev/shm` 为空，无残留 qsync
  进程，节点原有文件保留。
- 2026-12-25 50GE 最小回归：
  `experiments/results/m9-hb-50ge-r1-20261225/` 包含
  `out/{lan,lan-direct,wan-tcp,wan-quic}/`（`results.csv`、
  `results.jsonl`、`env.json`、`status.json`、`logs/`）、
  `config-lan.json`、`config-lan-direct.json`、`config-wan-tcp.json`、
  `config-wan-quic.json`、`run_m9_hb.py`、`set_leaf_pfifo.py`、
  `orchestrate-r1.sh`、`qsync-r1`、`overall.log`、
  `overall-status.json`、`launcher.pid`、`orchestrate.out`、
  `raw_notes.md` 和 `SHA256SUMS`（59 文件校验通过）；5 个 measured
  全部 `rc=0`、`size_ok=true`、`sha_ok=true`；`overall-status.json`
  为 `finished_with_errors`/rc=1 仅因 `lan-direct` 脚本未剥离 ANSI
  颜色码的匹配误报，`overall.log` 中 server 日志包含
  `requested_write_mode=direct`、`effective_write_mode=buffered` 与
  “used buffered I/O”告警；`overall.log` 记录 bond 恢复 `layer2`、
  `rmem_max/wmem_max=212992`、TCP CC `cubic`、leaf 恢复默认
  `mq/fq_codel`，自建 `/dev/shm` 工作目录已清理、无残留 `qsync-r1`
  进程；本地归档与 SHA-256 一致，远端 raw 目录保留。
- 2026-12-25 commit 流水线 NVMe A/B：
  `experiments/results/m9-nvme-pipeline-ab-20261225/` 包含
  `xfs/results/`、`ext4/results/`（`results.csv`、`results.jsonl`、
  `env.json`、`status.json`、`logs/`）、`bin/`（current/control 二进制、
  runner、`ssh-local`）、`logs/{xfs,ext4}.runner.out`、`overall.log`、
  `overall-status.json`、`orchestrate_pipeline_ab.sh`、
  `orchestrate.out`、`launcher.pid`、`orchestrate.pid`、`raw_notes.md`
  和 `SHA256SUMS`（119 文件校验通过）；每 FS 16 行（4 warmup +
  12 measured），合计 32 行全部 `rc=0`、`size_ok=true`、无 sidecar，
  每 FS 4 个 measured run1 SHA-256 通过；warmup fd 采样确认 direct
  臂为 `2100002,2140002`、buffered 臂仅 `2100002`；自建 tmpfs 源与
  目标数据已清理，无残留 qsync server；本地归档与 SHA-256 一致，
  远端 raw 目录保留。
- 测试后检查：两端 bond `xmit_hash_policy` 恢复 `layer2`，`rmem_max`
  恢复 `212992`，`net.core.netdev_max_backlog` 恢复 `1000`，TCP CC 恢复
  `cubic`，A/B slave qdisc 均恢复默认 `mq 0:` + 63×`fq_codel`
  `memory_limit=32MB`，B 端 slave ring 恢复 1024/1024，bond0 qdisc 为
  `noqueue` 且无残留 filter；测试目录 `/dev/shm/m9-hb-50ge` 和临时
  metrics 文件已清理（原有 `/dev/shm/testfile` 等文件保留），无残留
  qsync/iperf3/gsosend/gsorecv3 测试进程；irqbalance 保持运行；远端
  诊断工具和结果保留。
