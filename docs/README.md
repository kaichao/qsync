# qsync 文档索引

qsync 是单文件、高吞吐、可断点续传的点对点传输工具。当前发布版本为
v0.9.0（2026-12-25，[发布说明](release-notes-v0.9.0.md)），加入常驻
server（TCP/QUIC）、SSH/SOCKS5 数据通道、显式高 BDP 调优、
`--write-mode direct`、接收端提交流水线和 bond 自适应流均衡。M1～M6 已完成；v0.1.0
和 v0.1.1 已发布；M7 WAN 实验（CUBIC vs BBR）完成；M8 QUIC 评估完成
（结论：仅老内核 WAN 条件化候选，目标平台继续 TCP+BBR）；M9 QUIC 数据面
Q0-Q5 完成（2026-12-13）：checkpoint 默认改为 16 MiB/100 ms 后 Q-G1
通过；P1 把 QUIC 默认设为 8 MiB chunk/inflight1，T1/T2 的 UDP 缓冲和
零拷贝写路径优化后，10 GiB Q-G2 达到 93.9%（103.3 vs TCP+BBR 110.0），
默认参数通过 85% 门槛；`auto` 在 LAN/新内核继续选 TCP。v0.2.0 已于
2026-12-13 发布（QUIC 数据面）；v0.3.0 已于 2026-12-14 发布
（多连接 QUIC，控制协议 v3，默认 1 连接）；P4 多连接 D1 原型完成
（2026-12-13）；D2 产品集成完成（2026-12-14），协议 v3、
`--quic-connections` 和
`--quic-udp-buffer` 已进入产品，默认仍 1 连接；D3 发布验证完成
（2026-12-14），D-G1 通过、D-G2 10 GiB N=4 边界，默认和 `auto` 不变。
W1-0（v0.3.0 10G WAN 基线与 profiling）完成（2026-12-14）：10 GiB
N=16 产品基线 325.3 MiB/s，接收端锁/Futex 约 38.2%、UDP rcvbuf
错误约 1.06–1.18M。W1-1（接收端缓冲、锁归因与分配器实验）完成
（2026-12-15）：锁/Futex 主因是 musl malloc/free 锁竞争；mimalloc/
jemalloc 将 N=16 提升约 5–7% 至 367–375 MiB/s，但未达 W1-2 门槛
447.7 MiB/s，通用回归中 10G WAN N=8 回退约 8–10%，TCP/1 Gbps WAN
无吞吐收益且 CPU/RSS 上升。按 W1-2 停止分配器替换方向，默认和 `auto`
不变。P6（W2）主 A/B 完成（2026-12-15）：10G WAN 10 GiB N=1/4/8
统一原型 harness 下 quinn BBRv1 中位数 122.1/281.8/343.0 MiB/s，
noq BBRv3 为 96.6/201.7/243.8（回退约 21–29%），s2n BBRv2 为
98.0/195.5 / N=8 0/3 成功（回退约 20–31%，N=8 超时），主门槛未通过；
停止 P6，继续 quinn，默认和 `auto` 不变，不启动 P5。SSH 数据通道保底
实现完成（2026-12-15）：`--data-path auto|direct|ssh`，独立 `ssh -N -L`
TCP 转发回退，控制协议不变；fake SSH e2e 通过；真实 OpenSSH 容器和跨机
10GE 验证完成（2026-12-22：显式隧道、`auto` 回退、SSH config 别名、
`ProxyJump`、`AllowTcpForwarding` 禁用错误路径、1 GiB kill -9 续传和跨机
10 GiB 传输通过）；2026-12-26 在 10GE 双机用接收端 iptables 完成端口段
阻断/`auto` 回退/放行验证（物理硬件防火墙/云安全组未验证）。方案评审（2026-12-22）确定继续采用
独立 `ssh -N -L` 隧道，不复用控制 SSH stdio、不需要新增 SSH 服务端端口，
隧道禁用压缩，Linux 上用 `PR_SET_PDEATHSIG` 清理异常退出的 `ssh -N`；
2027-01-02 实现 `qsync send` 固定最多 3 条独立 `ssh -N -L` 多隧道
（`--ssh-carriers auto|1|2|3`，默认 `auto = min(3, parallel)`，按
`i % N` 轮询数据流，额外隧道失败降级，主/额外隧道启动失败最多重试 3 次）。
SOCKS5 TCP 数据通道实现完成（2026-12-15）：
`--data-path socks5` + `--socks5`（可选认证），外部 SOCKS5 `CONNECT`、
强制 TCP、控制协议不变；fake SOCKS5 e2e 通过；2026-12-26 用本机 OpenSSH
`ssh -N -D` 真实 SOCKS5 代理完成 1 GiB 传输（162.7 MiB/s）和 kill -9
续传验证；认证/远端代理/异常与独立性能基准待执行。
常驻 server 实现完成（2026-12-15）：`server --control-socket/--start/
--stop` 与 `send --server-socket`，权限 0600 本机 Unix socket、无新增鉴权、
串行会话，控制协议 v3 不变；TCP 已通过 fake SSH e2e 与真实 OpenSSH 跨机
10 GiB 连续传输/busy/kill -9/stop 续传验证；QUIC/`both` 扩展已实现并通过
fake SSH e2e（每会话独立 QUIC endpoint、端口复用、both 传输切换、
`--start` 参数转发）以及真实 OpenSSH 跨机 10 GiB QUIC 连续传输、busy、
kill -9 sender/server、stop/restart 续传验证（10 GiB 约 212–230 MiB/s，
SHA-256 一致）；每会话 QUIC endpoint 创建约 0.8 ms（N=1）到 3.5–6.0 ms
（N=16），相对 45 s 传输可忽略。设计见 `docs/persistent-server.md`。
高带宽测试计划 10GE 阶段完成（2026-12-16）：使用 v0.3.0 发布二进制和
10 GiB 非周期随机 tmpfs 数据；10GE LAN TCP+BBR/`auto` 正向中位数
1121.1/1121.3、反向 1115.1/1114.9 MiB/s（接近 10GE 线速），QUIC N=1
正向 216.5、反向 229.0 MiB/s；10G WAN 正向 6 条件（100/200 ms ×
0.01/0.1/1%，netem 10gbit）TCP 为 203.4/188.2/128.4/97.4/86.0/56.6
MiB/s、QUIC N=1 为 169.0/141.6/110.1/97.7/80.0/62.9 MiB/s，`auto` 在
支持 BBR 的新内核发送端全部选 TCP；全部 72 次正式测量 SHA-256 通过、
UDP 错误为 0。本轮使用一次性 `server --stdio`，不是常驻 server；
WAN 反向/老内核 CUBIC 和 10GE 扩展扫描后由 v0.9.0 混合内核补全矩阵覆盖
（2026-12-25/26，158 measured + 50 warmup 全部通过：LAN 扫描 QUIC N8
正向/反向 609.5/1080.4、TCP P32 1121.1/1119.0 MiB/s；WAN 反向 `auto`
全部选 QUIC，`quic`/`auto` 65.6–147.8；老内核 CUBIC 0.01% 为
135.5/64.6、0.1%/1% 仅 8.4/1.8/5.6/1.0 MiB/s）；10GE 收尾验证（v0.9.0
常驻 server 最小回归、SSH/SOCKS5 实路径与 iptables 端口段）全部通过
（2026-12-26，常驻与一次性差异 -2.1%～+1.8%）；200GE 待执行；
50GE LAN 已于 2026-12-18 完成，见
[50GE 报告](../experiments/reports/m9-hb-50ge.md)。详见
[10GE 报告](../experiments/reports/m9-hb-10ge.md)。
常驻 server 对照完成（2026-12-16）：HEAD `9de8845` 二进制在完整
10GE LAN 双向 + WAN 正向 6 条件上复用常驻 server，72/72 正式测量
`rc=0`、size/SHA 通过；与一次性 v0.3.0 结果相比，24 组中位数变化的
中位数为 -0.06%（范围 -5.56% 到 +1.48%），未发现系统性吞吐差异；
常驻总耗时与一次性两阶段活动耗时几乎相同（约 3 小时 02 分）。详见
[常驻 server 对照报告](../experiments/reports/m9-hb-10ge-persistent.md)。
高带宽 50GE 阶段完成（2026-12-18，常驻单 server 多连接，32 GiB）：
LAN 正向 TCP/`auto` 中位数 3678.5/3213.7 MiB/s，反向 TCP 2182.6；
QUIC N=1 正向 494.1、N=8 多连接 2098.8 MiB/s；39/39 正式测量通过。
正向 TCP 受 LACP slave 偏斜、单连接约 1 GiB/s 和接收端扩展限制，
未达 50GE 线速；接收端诊断与 netem v3（2026-12-21）在源端口均衡流 +
UDP GRO 下取得无 netem 47.0Gbps（约 48.4Gbps wire）、0–0.002% 丢包
基线；txdiag（2026-12-21）将发送侧突发丢包定位为 A bond slave 叶子
`fq_codel` 的 CoDel AQM（增大 limit/memory 无效，放宽/关闭 CoDel 或
改用 `pfifo` 叶子可消除），剩余 netem 0.01% GSO 46 分段粒度丢包和
B 端 NIC `rx_discards_phy`（0.014–0.019%，baseline 0.037–0.076%），
50GE WAN 正式矩阵暂不启动（历史决定）。2026-12-24 完成 50GE WAN 仿真
6 条件基线（`pfifo` leaf、ring 1024、预热；总丢包约为 netem 注入 +
B 端约 0.003%–0.018% PHY 底噪，GSO 46 分段粒度已量化），随后完成
qsync 产品路径 1 GiB/32 GiB 烟测（均通过，32 GiB `auto` 选 TCP+BBR，
`205.7 MiB/s`），并启动 6 条件正式矩阵；该矩阵按计划于 2026-12-24 中止，
完成 18/18 warmup 和 20/54 measured，保留 partial raw 并转入单轮优化探索；
round 1/2 在 100ms/0.01%/50gbit、8 GiB 单次条件下确认默认 TCP socket
buffer 上限为主要限制：TCP P16/P32 398.0/772.9（P8 205.1），临时将
两端 `tcp_wmem/tcp_rmem` 最大值升至 32 MiB 后 P8/P16 达 1058.3/1835.1
MiB/s，QUIC N8 为 908.9 MiB/s；随后实现可选 `--tcp-socket-buffer`
（默认未启用、保持 OS 自动调优，仅显式设置 TCP 数据 socket buffer），
fmt/clippy/218 项测试及静态 musl 构建通过；产品路径 8 GiB 6 条件小覆盖中
P16+BUF32（未改 `tcp_wmem/tcp_rmem`）达 2086.8/1906.7/1423.1/
1200.4/1066.8/778.5 MiB/s（100/200ms × 0.01%/0.1%/1%），较默认 TCP P8
提升约 10–13.5×，全部 rc=0/size/SHA 通过。随后完成 QUIC 32 GiB 稳态
单轮探索（100ms/0.01%/50gbit、`parallel=32`）：N4/N8 为 988.2/1110.0
MiB/s，N8 相对 N4 仅 +12.3%、仍约 1 GiB/s，CPU 未饱和、UDP 错误 0；
随后用 `--inflight-chunks 2` 验证：N4 977.6（持平）、N8 1346.9 MiB/s
（+21.3%），但 N8 接收端 CPU 约 7 核、RSS 约 410 MiB、UDP rcvbuf
错误 2345，仍约为每连接 32 MiB 窗口上限的 53%。2026-12-24 16 小时
后台矩阵完成（183 measured + 61 warmup 全部通过）：调优 TCP P16+BUF32
6 条件 884.7–2643.9 MiB/s（默认 TCP 12.5–16.4×），调优 QUIC N8+I2
578.4–1358.7 MiB/s（默认 QUIC 5.3–7.7×；`inflight=4`/UDP 128 MiB
无吞吐收益），TCP 高 1.53–1.93×；默认 WAN 6 条件正式矩阵完成
（QUIC N1 全条件高于 TCP P8，`auto` 全部选 TCP+BBR）；LAN 全量回归
完成（TCP REV +13.9%、FWD +1.8%、P8 +15.4%，QUIC N8/N16 -8.7%/-12.6%、
P32 -6.0%）。2026-12-25 最小验证（§7.18）：P1/P1B 用旧/新二进制在
50GE LAN 做 16 GiB 三 case 和 32 GiB QUIC N8/N16 同轮 A/B，new/old
差异 -1.5%/-3.9%/+0.4% 与 -1.5%/+0.8%，未复现 QUIC N8/N16 降幅，
默认路径无代码回归（本会话绝对吞吐下降属会话/节点状态差异）；P2
QUIC 流控窗口原型（32/8/32、64/16/64、128/32/128 MiB，100ms/0.01%/
50gbit、16 GiB、N8 P32 inflight=2）measured 中位数
1294.4/1176.1/1171.3 MiB/s，放大窗口无收益（-9.1%/-9.5%）且内存与
UDP rcvbuf 错误增加，冻结 QUIC 调参、不新增 `--quic-window`。显式
高 BDP 调优用法已写入用户指南（默认值/`auto` 不变）。2026-12-25 C2
同 inode 对齐 `O_DIRECT` 写路径产品化为显式 `--write-mode buffered|direct`
（默认仍 buffered），C1 原型与 `QSYNC_WRITE_MODE` 环境变量移除，协议/
meta/默认值不变；8 GiB 产品路径验证通过（XFS direct 相对 buffered
+229.7%–248.1%、ext4 +179.1%–206.4%，tmpfs 回退且 -0.0%），见 50GE
报告 §7.19。2026-12-25 50GE 最小回归 5/5 measured 通过（LAN 默认 TCP
3191.0、调优 QUIC 1244.6、调优 TCP P16+BUF32 direct 回退 2846.6、
WAN 调优 TCP 2669.7、WAN 调优 QUIC 1363.4 MiB/s），WAN 与 16h 基线
一致，tmpfs direct 回退日志与告警验证通过；独立 NVMe commit 流水线
真实磁盘 A/B 32 行全部通过（buffered 模式 XFS +35.3%、ext4 +12.6%，
direct 0.0%/+0.7%），保留当前流水线，详见 50GE 报告 §7.20。
50GE LAN 性能优化（2026-12-22）完成
profiling、mmap 写路径实验、磁盘/tmpfs 与 checkpoint 对照、本地存储
评估及传输层 bond 自适应流均衡（`layer3+4`/未知策略按源端口探测，
`layer2+3`/`layer2` 检测后回退）：mmap 写路径因普通磁盘回退、未验证
NVMe，随后已移除并恢复 `pwrite`；均衡后各并行度 slave 占比约 50/50，
FWD-P16 中位 5234.2 MiB/s（约 iperf3 基线 93%）、REV-P8 提升 26.4%；
当前节点存储写仅约 0.4–0.6 GB/s，50GE 存储到存储后续需本地 NVMe。
截至 2026-12-25，50GE WAN 默认/调优正式矩阵、LAN 全量回归、最小验证
（P1/P1B 回归 A/B、P2 QUIC 流控窗口原型）、C2 写路径产品化、50GE
最小回归及 commit 流水线真实磁盘 A/B 已完成
（见 50GE 报告 §7.17–§7.20），50GE NVMe 存储到存储矩阵
未执行；10GE 扩展/反向/老内核补全矩阵已完成（2026-12-25/26，v0.9.0，
158 measured + 50 warmup 全部通过），10GE 收尾验证（常驻 server 最小
回归、SSH/SOCKS5 实路径、iptables 端口段）2026-12-26 全部通过；独立
NVMe 单机
loopback 最小验证完成（2026-12-22，2×NVMe RAID0/XFS），复现同 inode
`pwrite` 争用且 8 GiB kill -9 续传/提交不变量通过；接收端写路径 Phase 0
微基准完成（2026-12-22，报告 §7.7）：同 inode `O_DIRECT` 约
6.7–7.0 GiB/s、16 MiB checkpoint `fdatasync` 中位 0.04 ms（XFS）/
0.13 ms（ext4），判定 C2 优先进入 Phase 1 原型、C3 保留回退；C1
单写者/写合并原型在 50GE tmpfs 完成 32 GiB A/B（2026-12-23，报告
§7.8）：相对 buffered 回退 38.7%–46.7%，不进入默认路径，原型已于
2026-12-25 移除；C2 同 inode 对齐 `O_DIRECT` 原型完成 NVMe 8 GiB A/B
与 50GE tmpfs 回退回归（2026-12-23，报告 §7.9）：NVMe/XFS 提升
276.7%–291.5%，NVMe/ext4 提升 174.1%–198.1%，P1 基本不变，
SHA/`kill -9` 续传/direct fd 通过；50GE tmpfs 自动回退 C0 且与
buffered 无可见退化。2026-12-25 C2 已产品化为显式
`--write-mode buffered|direct`（默认仍 buffered，移除
`QSYNC_WRITE_MODE` 原型开关），协议、meta 布局和默认值未改，C3 不启动
（产品路径验证见 50GE 报告 §7.19）；
50GE/LAG/NVMe/多常驻 server 并发等环境专项仍暂不启动（见
[路线图](roadmap.md) §10.5）。
详见 [50GE 报告](../experiments/reports/m9-hb-50ge.md)。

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
| SSH 数据通道 | `--data-path auto\|direct\|ssh`，独立 `ssh -N -L` TCP 转发回退；2027-01-02 新增 send 固定最多 3 条独立 `ssh -N -L` 多隧道（`--ssh-carriers auto\|1\|2\|3`，默认 `auto = min(3, parallel)`，数据流按 `i % N` 轮询，额外隧道失败降级，主/额外隧道启动失败最多重试 3 次） | 实现完成（2026-12-15）；方案评审确定独立隧道（2026-12-22，不复用控制 SSH stdio，不新增 SSH 服务端端口，禁用隧道压缩，Linux `PR_SET_PDEATHSIG` 防遗留）；fake SSH e2e、真实 OpenSSH 容器和跨机 10GE 验证通过（2026-12-22：显式隧道、auto 回退、SSH config 别名、ProxyJump、AllowTcpForwarding 禁用错误路径、1 GiB kill -9 续传、10 GiB 传输）；2026-12-26 在 10GE 双机用接收端 iptables 完成端口段阻断/`auto` 回退/放行验证（物理硬件防火墙/云安全组未验证）；2027-01-02 完成 send 多隧道与公共 `ssh_carriers` 抽取，fake SSH e2e 新增 8 项，fmt/clippy/workspace 295 项测试（e2e 76 项）通过，真实 OpenSSH 多隧道实机验证待执行；见 [ssh-data-channel.md](ssh-data-channel.md) §10 |
| SOCKS5 数据通道 | `--data-path socks5` + `--socks5`，外部 SOCKS5 TCP `CONNECT`（可选认证） | 实现完成（2026-12-15）；fake SOCKS5 e2e 通过；2026-12-26 用本机 OpenSSH `ssh -N -D` 真实 SOCKS5 代理完成 1 GiB 传输（162.7 MiB/s）和 kill -9 续传验证；认证/远端代理/异常/独立性能基准待执行 |
| qsync receive（SSH pull） | 接收端发起 SSH，隐藏 `qsync sender --stdio`；默认 `ssh` 反向转发，新增 `direct`/`auto` 直连 TCP/QUIC、send 能力复用及固定最多 3 条反向 SSH 多承载 | 最小实现（2026-12-30）与真实 OpenSSH 容器验证通过；阶段 1（2027-01-02）新增 `--data-path`、`--protocol`、`--quic-*`、`--tcp-socket-buffer`、`--port-range`、`--data-bind`、`--data-host`；阶段 2（2027-01-02）新增 `--ssh-carriers auto\|1\|2\|3`（默认 `min(3, parallel)`）、独立 `ssh -N -R` 额外承载、失败降级/端口重试和重复 `--connect` 轮询流分配；公共 `ssh_carriers` 抽取并接入 send；fake SSH e2e 76 项、workspace 295 项测试通过，fmt/clippy 通过；50GE 与 1 Gbps/多千兆实机性能回归待执行；见 [ssh-data-channel.md](ssh-data-channel.md) §9 与 [receive-data-path-optimization.md](receive-data-path-optimization.md) |
| 带宽限制（`--bw-limit`） | 发送端共享节拍器聚合限速，覆盖 TCP/QUIC/SSH/SOCKS5/`auto`/常驻 send/receive | 实现完成（2027-01-01）并复查通过；fmt/clippy/workspace 245 项测试通过（覆盖 TCP/QUIC/SSH 隧道/SOCKS5/`receive` 转发/常驻 send/续传和 idle timeout）；见 [bandwidth-limit.md](bandwidth-limit.md) |
| checkpoint/meta 持久化优化 | meta v2 快照 + 增量日志、周期压缩、v1 兼容迁移、提交触发宽限期 | 实现完成（2027-01-02）；fmt/clippy/workspace 260 项测试通过；50GE/LAN 性能回归与 NFS 实机烟测待执行；见 [checkpoint-meta-optimization.md](checkpoint-meta-optimization.md) |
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
