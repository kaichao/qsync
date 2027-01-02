# AGENTS.md

本文件是 qsync 仓库的根级编码代理规范，适用于 Claude Code、Codex 及其他编码工具。
根目录只保留这一份 AGENTS.md；除非未来某个子树出现明显不同的规则，不要新增子
AGENTS.md。`CLAUDE.md` 只负责把本文件导入 Claude Code。

## 1. 先读文档

按顺序阅读：

1. `README.md`：当前状态、容器优先入口和可运行命令。
2. `docs/user-guide.md`：用户安装、容器部署、传输、续传和故障排查。
3. `docs/roadmap.md`：当前缺口、M6 计划、部署边界和功能取舍。
4. `docs/README.md`：文档索引和阶段状态。
5. `docs/quic-data-plane.md`：M9 QUIC 数据面的设计、协议和实施方案。
6. `docs/v0.1-implementation-spec.md`：协议、CLI、meta/checkpoint 和验收标准。
7. `docs/project-layout.md`：目录边界和多阶段原型规则。
8. `experiments/reports/m5-baseline.md`：真实 sshd 容器基线、故障测试、瓶颈和限制。
9. `experiments/reports/m5-physical.md`：物理 10GE 基线。
10. `experiments/reports/m5-nat.md`：容器 NAT/防火墙和端口段验证。
11. `experiments/reports/m4-ssh-integration.md`：真实二进制链路、验证和限制。
12. `experiments/reports/m3-resume.md`：checkpoint/续传的实验依据。
13. `experiments/reports/m9-q0.md`：quinn 静态 musl、老内核/新内核 WAN
    验证和 10 GiB 决定性单元；M9 Q1 的输入。

## 2. 项目目标与边界

qsync 是单文件、高吞吐、可断点续传的点对点传输工具，目标文件为 10 GB 以上。
M4 真实二进制链路已完成；M5 已完成 Docker 真实 sshd 容器网络和物理 10GE 的
1/10 GiB 基线、真实 SSH kill -9 续传检查、容器 NAT/防火墙验证，以及
ACK 丢失和最终 rename 故障的自动化测试。

主要运行形式是容器内的 qsync 进程。计算框架的 node-agent 属于外部组件：
qsync 不实现 node-agent，也不要求它理解 qsync 控制消息。qsync 只要求 receiver
的 SSH 端点能执行 `qsync server --stdio`，并放行数据端口段；仅 SSH 可达时
还需允许 TCP 端口转发（`AllowTcpForwarding`）；使用外部 SOCKS5 代理时，
代理需能访问接收端数据端口并允许 TCP `CONNECT`。SSH pull 型 `qsync receive`
则要求源端 sshd 允许 remote TCP forwarding，且源端安装包含隐藏
`sender --stdio` 的同版本 qsync。

必须保持的边界：

- 只传单个普通文件；不做目录、多文件、递归同步、压缩、去重或增量差异。
- 默认 `--protocol auto`；v0.1.1 起数据监听为 IPv4/IPv6 双栈。发送端
  能用 BBR 时走 TCP+BBR；不能时启动 TCP/QUIC 双数据面并探测，QUIC
  握手 RTT ≥ 10 ms 或握手丢包选 QUIC，否则 TCP。也可用
  `--protocol tcp` 或 `--protocol quic` 显式覆盖。QUIC 仅用于无法启用
  内核 BBR 的 WAN 发送端，见 `docs/quic-data-plane.md`。
- WAN 优先要求发送端内核 >= 4.9 并启用 BBR；CentOS 7（3.10）无 BBR，
  由 `auto` 选 QUIC，不作为默认 TCP WAN 目标平台。Q4 仍需在目标内核和
  真实 WAN 路径复核。
- 不做服务管理器、Web UI、自动并行度探测或运行时自适应调参。
- 避免过度设计与面向单一环境的过度优化：优先通用传输工具的功能、正确性、
  可移植性和跨环境收益。面向具体测试环境（特定 NIC/LAG/bond、存储、文件
  系统、CPU/NUMA 拓扑或带宽）的调优、参数、脚本和实验只作为诊断与验证，
  不作为通用实现前提或默认值；只有被 profiling/实验证明是通用瓶颈且跨环境
  无明显回退的优化，才进入产品代码和默认路径。环境专项按需启动，不预先维护。
- 默认每次 `qsync send` 通过 SSH 启动一次性 `qsync server --stdio`；可选常驻
  server（`--control-socket`/`--start`/`--stop`，`--transport tcp|quic|both`）
  通过权限 0600 本机 Unix socket 控制，`send --server-socket` 经 SSH
  `server --attach` 串行复用，不新增控制面鉴权。每次会话独立创建并释放
  TCP/QUIC 数据面，不跨会话复用 QUIC endpoint；不做并发会话或排队。
- 控制面/数据面分离：控制走 SSH stdio，数据走独立 TCP；node-agent 不得自定义
  代理数据面。默认直连；`--data-path auto` 在零条直连 TCP 连接成功时回退到
  独立 `ssh -N -L` TCP 隧道，`direct` 只直连，`ssh` 强制隧道，`socks5`
  强制经外部 SOCKS5 TCP 代理（可选用户名/密码认证）；`ssh`/`socks5` 只支持
  TCP，`--protocol quic` 与二者组合为参数错误，QUIC 不经隧道或代理。
  控制协议、帧格式和恢复语义不变。固定最多 3 条 send 多 SSH 隧道已于
  2027-01-02 实现：`--ssh-carriers auto|1|2|3`（默认
  `auto = min(3, parallel)`，显式 N 须 `N <= parallel`，仅 ssh/auto 回退
  生效，direct/socks5 不建隧道），收到 `Ready.tcp_port` 后启动 N 条独立
  `ssh -N -L` 隧道，`parallel` 条流按 `i % N` 轮询；主/额外隧道启动失败
  最多重试 3 次并更换本地端口，额外隧道仍失败降级，窗口后或传输中隧道
  退出不做运行时替换/重连，重跑按 `.part`/`.meta` 续传；共享
  `crates/qsync/src/ssh_carriers.rs` 承载进程/端点管理。
- SSH pull 反向模式 `qsync receive`（2026-12-30 新增，2027-01-02 阶段 1）：
  接收端主动 SSH 到源端执行隐藏 `qsync sender --stdio`，控制仍走 SSH stdio，
  数据走独立帧；默认 `--data-path ssh` 经同一 SSH 的
  `-R 127.0.0.1:R:127.0.0.1:L` 反向转发 TCP；显式 `--data-path direct|auto`
  支持源端直连接收端 TCP/QUIC（auto 零直连成功回退 SSH，QUIC 不走隧道），
  复用 send 的 `flow_balance`/BBR/socket buffer/QUIC 多连接能力，默认仍保持
  loopback+SSH 加密语义；不把数据混入控制 stdio，不新增协议版本或常驻
  receive；固定最多 3 条反向 SSH 多承载已于 2027-01-02 实现
  （`--ssh-carriers auto|1|2|3`，默认 `auto = min(3, parallel)`，主 SSH
  承载控制和承载 1、额外 `ssh -N -R` 承载 2/3，隐藏 sender 接收重复
  `--connect` 并按 `i % N` 轮询 `parallel` 条流，额外承载失败降级，不做
  运行时增益扩容/弹性加流）。
- 可选发送端带宽限制 `--bw-limit SIZE`（2027-01-01 实现）：
  在 `qsync-core` 发送数据面用跨连接/stream 共享的节拍器按 CHUNK_DATA
  payload 字节限速，统一覆盖 TCP/QUIC/直连/SSH 隧道/SOCKS5/`auto`/常驻
  send；`receive` 把它转发给远端 `sender --stdio`。`server` 不接受该参数，
  不提供接收端强制限速，SSH 控制通道不限速；不改变协议、帧格式、`.meta`
  和续传语义；未设置时不引入热路径开销。fmt/clippy/workspace 测试通过。
  详见 `docs/bandwidth-limit.md`。
- checkpoint/meta v2（2027-01-02 实现）：`.meta` 单文件 = v2 快照
  （`version=2`、bitmap、hashes、快照 BLAKE3）+ append-only `QSNJ` 增量日志
  （`seq` 严格递增、每记录 `64 + 40N` 字节、带记录校验）；常规提交只追加
  日志并 `sync_all`，超过 `max(1 MiB, snapshot_len/2)` 时原子压缩为 v2 快照；
  尾部未完成/校验失败记录且后续无有效记录时截断恢复，中间损坏或 checksum
  有效但违反版本/序号/内容约束时报错；`prepare` 兼容读取并迁移进行中的 v1
  meta，旧版本拒绝 v2（降级续传需 `--overwrite`）；`idle_workers` 提交增加
  5 ms 连续空闲宽限期。不改变控制协议、帧格式、CLI 参数/默认值、`.part`/
  `.meta` 路径和 `fdatasync(.part) → meta 持久化 → ACK` 顺序；常规提交不得
  克隆/编码完整 `TransferMeta`。详见 `docs/checkpoint-meta-optimization.md`。
- 生产代码只有 `crates/qsync-core`（数据平面库）和 `crates/qsync`（CLI/SSH/server）。
- `qsync-core` 不得依赖 `clap`、SSH、进程管理或 CLI 逻辑。
- `prototypes/` 和 `experiments/` 不进入发布构建。
- 不新增插件框架、传输工厂、协议注册表或无明确复用需求的 crate。

## 3. 当前阶段

已完成：

- M1：多 TCP 连接吞吐基线，`prototypes/src/bin/m1_tcp.rs`。
- M2：56 B 帧、BLAKE3、chunk 哈希、调度、ACK，`m2_chunk.rs`。
- M3：`.part`/`.meta`、bitmap、checkpoint、kill -9 恢复，`m3_resume.rs`。
- M4：SSH JSON 控制协议 + 真实 `qsync` 二进制 + TCP 数据面；
  `crates/qsync-core/src/transfer/` 和 `crates/qsync/src/`。
- M5 容器网络基线：Docker 双容器真实 sshd，1/10 GiB、并行度 1/2/4/8 扫描；
  以及真实 SSH kill -9 续传检查。入口为
  `experiments/scripts/run_m5_baseline.py`、`run_m5_resume.py`，结论见
  `experiments/reports/m5-baseline.md`。
- M5 物理 10GE 基线：CentOS 7、静态 musl、10 GiB；tmpfs 目标达到
  10GE 线速，`/data` 磁盘目标约 750 MiB/s。结论见
  `experiments/reports/m5-physical.md`。
- M5 NAT/防火墙验证：client/router/server 三容器，DNAT + MASQUERADE，
  `FORWARD` 只放行 SSH 22 和数据端口段；3/3 正向校验通过，范围外端口 3/3
  被拦截。入口为 `experiments/scripts/run_m5_nat.py`，结论见
  `experiments/reports/m5-nat.md`。
- M5 故障注入自动化：ACK 丢失用“sender 持有过期 bitmap”验证已提交 chunk
  的幂等重传；真实二进制 e2e 覆盖 rename 前和 rename 后删 meta 前两种残局。

M6 发布闭环已完成：`v0.1.0` tag 触发 CI 构建并上传 GitHub Release，产物已
通过 SHA-256 校验和真实跨机传输验证。
v0.1.1 已完成最小进度行（百分比/速率/ETA）和 IPv4/IPv6 双栈数据监听。
物理 10GE 的 tmpfs 结果已达到线速，不支持再做批量 ACK 或 Tokio 化；TCP
socket buffer 默认仍由 OS 自动调优，仅提供显式可选 `--tcp-socket-buffer`。
v0.1 基线不实现无 SSH 的独立接收模式；node-agent 的 sshd 已覆盖无宿主
sshd 的部署。只有完全不允许 SSH 时，才在后续版本评估独立直连接收。
SSH pull 型 `qsync receive` 已于 2026-12-30 实现，见下。

M9 QUIC 数据面已完成设计，Q0 栈验证通过（2026-12-12），Q1 数据面抽象、
Q2 显式 QUIC、Q3 `auto`、Q4 产品路径矩阵与 v0.2.0 发布完成
（2026-12-13）。设计见 `docs/quic-data-plane.md`，Q0/Q4 结果见
`experiments/reports/m9-q0.md`、`experiments/reports/m9-q4.md`。
Q0 使用 `prototypes` 的 `m9` feature，未改生产代码；老内核 10 GiB、
100 ms/0.1% 下 quinn 106.3 MiB/s vs TCP+CUBIC 7.5（14.18×），新内核
10 GiB 下为 TCP+BBR 的 82.6%（1 GiB 86.2%），未达 Q-G2 的 85% 但
非阻塞。Q1 已在 `qsync-core` 引入 `DataStream`、`send_streams()`、
`run_streams()`；Q2 已落地控制协议 v2、server
`--transport tcp|quic|both`、client `--protocol tcp|quic`、quinn 0.11
数据面、证书 pin 和阻塞适配。Q3 已将默认改为 `--protocol auto`：本机
BBR 探测决定启动 `tcp` 还是 `both`，`both` 下用 QUIC 握手 RTT/丢包
选择，超时回退 TCP，证书错误不降级；选择规则、证书分类和
loopback/netem 路径已测。Q4 产品路径：10GE LAN QUIC 64.5 MiB/s vs
TCP 1105.4；10 GiB 新内核 QUIC 56.6 vs TCP+BBR 105.2（53.8%，Q-G2
未达 85% 但非阻塞），老内核 QUIC 53.4 vs TCP+CUBIC 7.2（7.4×，
Q-G1 通过）；容器 NAT/UDP、loopback SHA/续传和 stress 通过；Q-G6 在
满 1 Gbps 下仍是风险。控制 SSH 已加 `ServerAliveInterval=15`，避免
慢速长传输的空闲控制连接被 NAT/防火墙丢弃。v0.2.0 已于 2026-12-13
发布。

Q5（2026-12-13）把 checkpoint 默认值改为 16 MiB/100 ms，真实二进制
复测：Q-G1 108.6 vs TCP+CUBIC 7.9（13.7×）；Q-G2 同轮 82.2%
（QUIC 90.7 vs TCP+BBR 110.3）。P1 随后把 QUIC 默认 chunk/inflight
改为 8 MiB/1（TCP 默认不变），默认值复验 10 GiB QUIC 101.2 vs
TCP+BBR 110.3（91.8%），Q-G2 通过；LAN 205.7，老内核 WAN 95.0
且正确选 QUIC、CPU 89–92%。T1 把 QUIC UDP 缓冲请求提高到 64 MiB，
配合 rmem_max 128 MiB 后 LAN 10 GiB 218–222、丢包归零；WAN 101.3
（91.6%）持平。T2 零拷贝写路径后 LAN 227.3、缺页 -93%，WAN 交替
103.3（93.9%），老内核 110.4。
Q4 的 checkpoint 组提交屏障是主要损失；修复后产品追平 Q0 原型
82.6%。Q-G6 仍是风险。P2/P3 暂不启动；P4 多连接 D1 原型完成
（2026-12-13，见 `docs/quic-data-plane.md` §13）：10GE LAN N=8
635–664 MiB/s（3.7–3.9×）；老内核 1 Gbps N=2–4 保持 link rate、
单核 CPU 降到 33–62%；10G WAN N=8 338.5、N=16 447.7、N=32 447.2
MiB/s，N=32 时 server 22 核，4–6 Gbps 未达；quiche BBRv2 单连接
65.4/71.0 也未快于 quinn 的 96.3，瓶颈更像服务端用户态包处理。
默认仍 1 连接。详见
`experiments/reports/m9-q5.md` 和 `experiments/reports/m9-multi.md`。

D2 产品集成完成（2026-12-14）：控制协议 v3
（`ready.quic={ports,cert_hash,connections}`）、`--quic-connections
1..=16` 默认 1、`--quic-udp-buffer` 总预算默认 64 MiB；
`QuicSession`/`QuicShard` 每连接独立 runtime/endpoint/socket，共享证书
和 frame pool；首版 fail-fast。产品路径 10GE LAN 老内核 3.10 接收端
N=1/2/4/8 为 186.5/343.7/474.4/500.7 MiB/s（N=8 inflight4 568.8），
新内核 5.4 接收端为 227.1/380.1/657.1/921.6，10 GiB N=8 为
1069.6–1079.9（抽验 SHA 通过），达到 700–1100 目标；老内核 1 Gbps
N=1/2/4 为 100.2/100.4/103.0，N=4 每条 `qsync-quic` 线程约
15–17.5%。默认和 `auto` 策略不变。详见
`experiments/reports/m9-d2.md`。

D3 发布验证完成（2026-12-14）：10GE LAN 正向 1 GiB N=1/2/4/8 为
212.0/332.9/463.9/519.0，10 GiB N=8 为 536.9；反向 10 GiB N=8 为
1076.0；老内核 1 Gbps 1 GiB N=4 为 101.0，10 GiB N=4 为 104.2
（N=1 的 94.9%，边界）。D-G1 通过；D-G2 主矩阵通过、10 GiB N=4
边界未达。kill -9、TCP↔QUIC、N↔1 续传全部 SHA 通过。默认和
`auto` 不变；10 GiB WAN 保守取 N=2。v0.3.0 已于 2026-12-14 发布；
控制协议 v3 与 v0.2.0 不兼容。详见
`experiments/reports/m9-d3.md`。

W1-0（v0.3.0 10G WAN 基线与 profiling）完成（2026-12-14）：v0.3.0
10G WAN 10 GiB 下 QUIC N=1/4/8/16 中位数 141.2/202.6/195.6/325.3
MiB/s，TCP+BBR（parallel 8，8 连接）188.4；N=16 接收端锁/Futex 约 38.2%、UDP
rcvbuf 错误约 1.06–1.18M，AEAD+BLAKE3 约 7.6%；发送端 GSO 已生效，
接收端 3.10 无 UDP GRO；反向 N=16 为 312.2（265.5–359.0）。go/no-go：
W1-1 优先验证接收端阻塞适配器/读路径与 UDP 接收缓冲。详见
`experiments/reports/m9-w1.md`。

W1-1（接收端缓冲、锁归因与分配器实验）完成（2026-12-15）：UDP 缓冲
64→256 MiB 使 N=16 rcvbuf 错误归零但吞吐仅 339.2→362.6 MiB/s；锁/Futex
主因是 musl malloc/free 锁竞争，阻塞适配器 `block_on` 与 commit/state
锁不是主因。mimalloc/jemalloc 主 A/B 将 N=16 提升约 5–7% 至
367–375 MiB/s，未达 W1-2 门槛 447.7 MiB/s；通用回归中 10G WAN N=8
回退约 8–10%，10GE LAN 正向 QUIC 提升 41–82%，TCP/1 Gbps WAN 无吞吐
收益且 CPU/RSS 上升。按 W1-2 停止分配器替换方向，不改默认。详见
`experiments/reports/m9-w1-1.md`。

P6（W2，2026-12-15）完成并停止：统一受控原型 harness 在 10G WAN
10 GiB N=1/4/8、repeat 3 交错下，quinn 0.11.12 BBRv1 中位数
122.1/281.8/343.0 MiB/s；noq 1.7.0 BBRv3 为 96.6/201.7/243.8
（-20.9%/-28.4%/-28.9%）；s2n-quic 1.93.0 BBRv2 为 98.0/195.5 /
N=8 0/3 成功（-19.8%/-30.6%，N=8 barrier 超时），且 s2n 旧内核
发送端存在 UDP GSO 不兼容。主门槛未通过，按停止条件不运行回归矩阵、
继续 quinn、不改产品代码/默认值/`auto`，不启动 P5。详见
`experiments/reports/m9-w2-p6.md`。

SSH 数据通道保底完成（2026-12-15）：新增 `--data-path auto|direct|ssh`；
独立 `ssh -N -L` 进程复用控制通道的 SSH 目标/配置和现有 sshd 端口，
不需要新增 SSH 服务端端口；经本地 loopback 转发到接收端
`ready.tcp_port`，控制协议和 server 不变。`auto` 仅在零条
直连 TCP 连接建立成功时回退，部分直连成功不混用隧道，QUIC 不经 SSH
隧道；`ssh` 强制 TCP 且不探测 QUIC。fake SSH e2e 覆盖显式隧道、自动
回退、直连不回退、拒绝 `quic+ssh`、隧道退出/禁用转发错误提示、进程
清理和隧道路径续传；真实 OpenSSH 容器和跨机 10GE 验证完成（2026-12-22）：
显式隧道、`auto` 回退、SSH config 别名、`ProxyJump`、`AllowTcpForwarding`
禁用错误路径和 1 GiB kill -9 续传通过，跨机 10 GiB 传输通过；2026-12-26
10GE 收尾在接收端用 iptables 端口段验证阻断、`auto` 回退和放行通过
（物理硬件防火墙或云安全组仍未验证）。
方案评审（2026-12-22）确定继续采用独立 `ssh -N -L` 隧道，不复用控制 SSH
stdio；隧道是可达性保底，不做控制协议改造，仅禁用压缩、Linux 上
设置 `PR_SET_PDEATHSIG` 避免发送端异常退出遗留 `ssh -N` 等低风险完善。
设计见 `docs/ssh-data-channel.md`。

2027-01-02 实现 `qsync send` 固定最多 3 条独立 `ssh -N -L` 多隧道：
`--ssh-carriers auto|1|2|3`（默认 `auto = min(3, parallel)`，显式 N 须
`N <= parallel`；仅 ssh/auto 回退生效，direct/socks5 不建隧道）；收到
`Ready.tcp_port` 后启动 N 条独立 `ssh -N -L` 隧道，`parallel` 条数据流
按 `i % N` 轮询到不同本地端口，主控制 SSH 不承担数据隧道。先抽取
`crates/qsync/src/ssh_carriers.rs` 公共层并让 `receive` 接入（行为不变），
再由 send 使用；本地端口去重、300 ms 启动稳定检查、主/额外隧道启动失败
最多重试 3 次（统一 `CARRIER_STARTUP_ATTEMPTS`）、额外隧道仍失败降级，
复用 `Compression=no`、`ExitOnForwardFailure=yes`、Linux
`PR_SET_PDEATHSIG` 和 RAII kill/wait；不做运行时隧道替换/重连，窗口后
退出由重跑按 `.part`/`.meta` 续传。不改 `qsync-core`、控制协议 v3、帧、
server、隐藏 sender 或续传语义；`--ssh-carriers 1` 保持单隧道兼容。
fake SSH e2e 新增 8 项覆盖单隧道、3 承载 5 流 2/2/1 分布、主/额外隧道
端口冲突重试、额外隧道持续失败降级、N>parallel 参数错误、已有状态续传
和 kill -9 续传；fmt/clippy/workspace 295 项测试通过（e2e 76 项）。真实
OpenSSH 多隧道传输/清理/续传与吞吐实机验证待执行。见
`docs/ssh-data-channel.md` §10。

SSH pull 反向接收 `qsync receive` 实现完成（2026-12-30）：接收端主动 SSH
到源端执行隐藏 `qsync sender --stdio`，控制协议 v3 与 56 B 帧/checkpoint/
续传语义不变，数据仍走独立 TCP 并经同一 SSH 的
`-R 127.0.0.1:R:127.0.0.1:L` 反向转发；本地 receiver 强制覆盖
`FileInfo.dest_path`/`overwrite`，数据 listener 只绑定 loopback，源端 sshd
需允许 remote forwarding。最小版本只支持 SSH 反向 TCP，不支持 SOCKS5、自动
重连、常驻 receive/`--blake3`（阶段 1 直连/QUIC 扩展见下条）。fake SSH e2e
6 项（正常、续传、本地覆盖、转发拒绝、端口竞争重试、远端源缺失）和真实
OpenSSH 容器验证完成（128 MiB SHA、
512 MiB kill -9 续传复用 4 chunks、`AllowTcpForwarding=no` 返回 rc=4 且
无残留进程）；跨机真实网络和 1 GiB 以上吞吐基准待验证。设计、边界和验证
记录见 `docs/ssh-data-channel.md` §9。

2027-01-02 完成 `qsync receive` 阶段 1（数据通路优化）：阶段 1 完成时
默认仍为 `--data-path ssh`（loopback + 单反向 TCP 隧道，阶段 2 见下条）；
新增 `--data-path
ssh|direct|auto`、`--protocol auto|tcp|quic`、`--quic-connections`、
`--quic-udp-buffer`、`--tcp-socket-buffer`、`--port-range`、`--data-bind`、
`--data-host`。直连模式不传 `-R`，复用 send 的直连 TCP/QUIC、`flow_balance`、
BBR、socket buffer 和证书 pin；`auto` 零条直连成功回退反向 SSH，部分直连
失败不混用，QUIC 只走直连；`ssh` 模式保持现有 `ExitOnForwardFailure` 与端口
重试，`auto` 省略该选项以允许转发被禁时直连继续工作。fake SSH e2e 覆盖
直连 TCP（转发禁用）、QUIC 多连接、auto 回退/直连成功、SSH_CONNECTION
地址、续传、端口范围和直连失败不重试；fmt/clippy/workspace 测试通过。
50GE 实机性能回归待执行。设计见
`docs/receive-data-path-optimization.md`，验证记录见
`docs/ssh-data-channel.md` §9.10。

2027-01-02 完成 `qsync receive` 阶段 2（固定反向 SSH 多承载）：
`--ssh-carriers auto|1|2|3`（默认 `auto = min(3, parallel)`，显式 N 须
`N <= parallel`；仅 ssh/auto 生效，direct/QUIC-only 不建反向承载）。
主 SSH 承载控制 stdio 与承载 1，额外 `ssh -N -R` 承载 2/3 复用 `--ssh`
配置/ProxyJump、`Compression=no`、`ExitOnForwardFailure=yes` 和 Linux
`PR_SET_PDEATHSIG`；额外承载启动有 300 ms 稳定检查，端口冲突最多重试 3
次，仍失败降级到已建立承载。隐藏 `sender --stdio` 的 `--connect` 可重复，
`parallel` 条流按 `i % N` 轮询；`--ssh-carriers 1` 保持单隧道行为，不改
`qsync-core`、控制协议 v3、帧、checkpoint/meta 或续传语义。fake SSH e2e
覆盖旧单隧道、auto 裁剪与上限 3、5 流 2/2/1 轮询、N>parallel 参数错误、
额外承载失败降级、端口重试、auto 回退/直连成功、错误清理和 kill -9
多承载续传；fmt/clippy/workspace 283 项测试通过（e2e 68 项）。真实
1 Gbps/多千兆吞吐和 50GE 实机性能回归待执行。验证记录见
`docs/ssh-data-channel.md` §9.11。

SOCKS5 TCP 数据通道完成（2026-12-15）：新增 `--data-path socks5`、
`--socks5 HOST:PORT` 及可选 `--socks5-user`/`--socks5-password`（RFC 1928
`CONNECT` / RFC 1929 认证），外部代理不归 qsync 管理；强制 TCP、不探测
QUIC、不自动回退，控制协议和 server 不变，支持续传。SOCKS5 不加密且
性能受代理转发和其出口拥塞控制限制，`auto` 的 BBR 只作用于发送端到代理
的 socket。fake SOCKS5 e2e 覆盖传输、续传、认证、参数错误和代理拒绝；
2026-12-26 10GE 收尾用本机 OpenSSH `ssh -N -D` 真实 SOCKS5 代理验证
1 GiB 传输（162.7 MiB/s）与 kill -9 续传（复用 8 chunks）通过；用户名/
密码认证、远端代理、代理异常和独立代理性能基准待执行。设计见
`docs/socks5-data-path.md`。

常驻 TCP server 完成（2026-12-15）：新增 `qsync server --control-socket`
前台常驻模式、`--start` 后台启动、`--stop` 停止和内部 `--attach` 中继，
以及 `qsync send --server-socket`。控制入口仅权限 0600 的本机 Unix socket，
无新增鉴权；串行会话，并发 attach 立即返回 busy，`--stop` 取消活动会话并
保留续传状态；控制协议仍为 v3，一次性 `--stdio` 和默认路径不变。真实
OpenSSH 跨机验证已完成（连续两次 10 GiB、busy、kill -9 sender/server 续传、
stop 中断重启续传、一次性回归）。

常驻 server 的 QUIC 扩展完成（2026-12-15）：`server --transport
tcp|quic|both`，`send --server-socket` 支持 `--protocol quic|auto`，每个
attach 会话独立生成证书/UDP socket/QUIC endpoint/runtime，结束后关闭
endpoint、join `both` 探测线程并释放端口；`auto` 在 `both` 下本机 BBR
可用时选 TCP，否则沿用 QUIC 握手探测；QUIC 数据面只直连，不经 SSH/SOCKS5。
fake SSH e2e 覆盖连续 QUIC 传输/续传、单 UDP 端口复用、`both` 传输切换、
`--start` 参数转发和 stop 清理；真实 OpenSSH 跨机 QUIC 10 GiB 验证完成
（2026-12-15）：连续两次传输、busy、kill -9 sender/server 续传、stop/restart
续传和一次性 64 MiB 回归均通过（约 212–230 MiB/s，SHA-256 一致）；每会话
QUIC endpoint 创建实测约 0.8 ms（N=1）到 3.5–6.0 ms（N=16）。设计见
`docs/persistent-server.md`。

高带宽测试计划 10GE 阶段完成（2026-12-16）：使用 v0.3.0 发布二进制、
10 GiB 非周期随机 tmpfs 数据和一次性 `server --stdio` 路径（不是常驻
server）。10GE LAN 双向 TCP+BBR/`auto` 中位数 1121.1/1121.3（正向）和
1115.1/1114.9（反向）MiB/s，接近 iperf3 的 1122–1128；QUIC N=1 为
216.5/229.0。10G WAN 正向 6 条件（100/200 ms × 0.01/0.1/1%，netem
10gbit、10 GiB）TCP 为 203.4/188.2/128.4/97.4/86.0/56.6 MiB/s，
QUIC N=1 为 169.0/141.6/110.1/97.7/80.0/62.9；`auto` 在新内核发送端
全部选择 TCP+BBR。全部 72 次正式测量 `rc=0`、size/SHA-256 通过、
UDP 错误为 0；未改代码或默认值。WAN 反向/老内核 CUBIC 和 10GE 扩展扫描
已由 2026-12-25/26 的 v0.9.0 混合内核补全矩阵覆盖（见下）；200GE 待执行；
50GE LAN 已于 2026-12-18 完成，见
`experiments/reports/m9-hb-50ge.md`。详见
`experiments/reports/m9-hb-10ge.md`（配置 `m9-hb-10ge.json`，runner
`run_m9_hb.py`）。

常驻 server 与一次性 server 的 10GE 对照完成（2026-12-16）：常驻端使用
HEAD `9de8845` 静态 musl（SHA-256 `b34bce22...`），一次性参照为 v0.3.0。
按接收端/固定 transport 分组启动常驻 server 并串行复用，完成 LAN 双向 +
WAN 正向 6 条件（最大一组 56 个连续会话），72/72 正式测量 `rc=0`、
size/SHA-256 通过、UDP 错误 0；24 组中位数变化的中位数为 -0.06%
（范围 -5.56% 到 +1.48%），未发现系统性吞吐差异；完整队列约 3 小时
01 分 55 秒，与一次性两阶段活动耗时几乎相同。注意两臂二进制版本不同。
详见 `experiments/reports/m9-hb-10ge-persistent.md`（配置
`m9-hb-10ge-persistent.json`）。

高带宽 50GE 阶段完成（2026-12-18）：使用 HEAD `5cd8678` 静态 musl、
32 GiB 非周期随机 tmpfs 数据、常驻单 server `--transport both` 串行
复用路径（`server_mode=persistent`；QUIC N=4/8/16 按 N 分组启动）。
两端 2×25G mlx5 组成 802.3ad LACP bond，测试期绑定到 NIC 所在 NUMA
的 16 CPU 并临时设 `xmit_hash_policy=layer3+4`，结束后恢复。39/39
正式测量 `rc=0`、size/SHA-256 通过（另有 13 次 warm-up 通过）。LAN
正向 TCP 中位数 3678.5 MiB/s（范围 3213.8–3750.1）、`auto` 3213.7
（全部选 TCP+BBR），反向 TCP 中位数 2182.6；QUIC N=1 正向 494.1、
反向 420.7。TCP 扩展扫描 P1/P8/P32 中位数 974.9/3243.0/2715.0；
QUIC 扩展扫描 N=1/4/8/16 中位数 505.1/1695.4/2098.8/1916.1
（N=8 最优点，N=16 下降且出现大量 `UdpRcvbufErrors`）。4 个独立
pinned iperf3 进程链路基线 5616.7 MiB/s（约 47.1 Gbps），qsync
尚未用满 50GE；正向 P8 存在 LACP slave 偏斜（最忙 slave 20.3–24.2
Gbps），P1 单连接与 P32 接收端扩展是后续 profiling 重点。50GE WAN
在 2026-12-21 仍未启动：接收端可行性诊断在源端口均衡流 + UDP GRO
下取得无 netem 47.0Gbps（约 48.4Gbps wire）、0–0.002% 丢包基线；
txdiag（2026-12-21）将发送侧突发丢包定位为 A bond slave 叶子
`fq_codel` 的 CoDel AQM 丢弃（增大 limit/memory 无效，`target=50ms`/
`interval=500ms` 或 `pfifo` 叶子可消除），A mlx5 TX 驱动无丢弃；
剩余为 netem 0.01% 的 GSO 46 分段粒度丢包和 B 端 NIC
`rx_discards_phy`（0.014–0.019%，baseline 0.037–0.076%）。2026-12-24
完成 50GE WAN 6 条件仿真基线（`pfifo` leaf、ring 1024、预热；
0.01%/0.1%/1% 条件下总丢包约为 netem 注入 + B 端约 0.003%–0.018%
PHY 底噪，GSO 46 分段粒度 max gap 46/92/138），仿真基线可用；随后
qsync 产品路径 1 GiB/32 GiB 烟测通过（32 GiB `auto` 选 TCP+BBR，
`205.7 MiB/s`），正式前向矩阵启动后按计划于 2026-12-24 中止（完成
18/18 warmup 和 20/54 measured，余下待优化后复测），partial raw 见
`experiments/results/m9-hb-50ge-wan-formal-partial-20261224/`。单轮优化
round 1/2（100ms/0.01%/50gbit、8 GiB 单次）确认默认 TCP socket buffer
上限为主要限制：TCP P16/P32 为 398.0/772.9 MiB/s（P8 205.1），临时将
两端 `tcp_wmem/tcp_rmem` 最大值升至 32 MiB 后 P8/P16 达
1058.3/1835.1 MiB/s，QUIC N8 为 908.9 MiB/s；测试后 sysctl/bond/qdisc
已恢复。随后实现通用可选 `--tcp-socket-buffer`（默认未设置、保持 OS 自动
调优；显式请求 TCP 数据 socket 的 SO_SNDBUF/SO_RCVBUF，截断/失败告警，
不修改 sysctl；仅影响 TCP，不计入 `--memory-limit`），一次性 server 由
send 透传，常驻 server 接收侧由启动参数固定；默认参数/协议未变，
fmt/clippy/218 项 workspace 测试及静态 musl 构建通过。随后用新二进制完成
50GE WAN 产品路径 8 GiB 小覆盖（100/200ms × 0.01%/0.1%/1%，系统
`tcp_wmem/tcp_rmem` 保持默认，P16+BUF32）：P16 为
2086.8/1906.7/1423.1/1200.4/1066.8/778.5 MiB/s，较默认 TCP P8
（205.1/190.7/131.0/97.3/86.6/57.5）提升约 10–13.5×；P8+BUF32 在
0.01% 为 1458.2/741.2 MiB/s；全部 rc=0/size/SHA 通过（raw 见
`m9-hb-50ge-wan-opt3-20261224/`、`...-opt4-20261224/`，报告
§7.12–§7.14）。随后完成 QUIC 32 GiB 稳态 round 5（100ms/0.01%/50gbit、
`parallel=32`、默认 chunk 8 MiB/inflight 1/UDP buffer 64 MiB）：N4/N8
分别为 988.2/1110.0 MiB/s（传输段 33.160/29.520 s，全部 rc=0/size/SHA
通过）；N8 相对 N4 仅 +12.3%、仍约 1 GiB/s 且扩展次线性，CPU 约
3–3.8 核未饱和、UDP 错误 0（raw 见 `m9-hb-50ge-wan-opt5-20261224/`，
报告 §7.15）。随后完成 QUIC `--inflight-chunks 2` round 6：N4
977.6（持平）、N8 1346.9 MiB/s（相对 opt5 +21.3%，传输段
24.328 s），仍约为每连接 32 MiB 窗口上限的 53%；N8 代价为 recv
CPU 696.5%（约 7 核）、RSS 409.7 MiB、recv UDP rcvbuf 错误 2345
（N4 24），全部 rc=0/size/SHA 通过（raw 见
`m9-hb-50ge-wan-opt6-20261224/`，报告 §7.16）。2026-12-24 16 小时后台
矩阵（A1/A2/B1/B2/C/D，183 measured + 61 warmup）全部完成并通过：调优
TCP P16+BUF32 6 条件 884.7–2643.9 MiB/s（默认 TCP 12.5–16.4×；P16
稳态 2637.4 优于 P32 2191.9）；调优 QUIC N8+I2 6 条件
578.4–1358.7 MiB/s（默认 QUIC 5.3–7.7×；inflight=4 与 UDP 128 MiB
无吞吐收益，UDP 128 仅消除 rcvbuf 错误），调优 TCP 高 1.53–1.93×；
默认 WAN 6 条件正式矩阵完成（QUIC N1 全条件高于 TCP P8，`auto` 全部
选 TCP+BBR）；50GE LAN 全量回归完成（TCP REV +13.9%、FWD +1.8%、P8
+15.4%，但 QUIC N8/N16 -8.7%/-12.6%、TCP P32 -6.0%，随后经 A/B 归因
列为无代码回归，见下条）。默认值/`auto` 未改；raw 归档
`experiments/results/m9-hb-50ge-wan-16h-20261224/`。PHY 底噪作为环境
限制单列，不继续做 NIC 专项调参。详见
`experiments/reports/m9-hb-50ge.md` §7.10–§7.17
（配置 `m9-hb-50ge.json`、`m9-hb-50ge-wan.json`，runner
`run_m9_hb.py`）。

2026-12-25 最小验证完成（P1/P1B/P2，报告 §7.18）：P1/P1B 用旧二进制
`a018e949...` 与当前二进制 `24a7ba4a...` 在 50GE LAN 做同轮 A/B
（16 GiB 三 case、32 GiB QUIC N8/N16，全部 `rc=0`/size/SHA 通过），
new/old 差异为 -1.5%/-3.9%/+0.4% 与 -1.5%/+0.8%，未复现 D 的
-8.7%/-12.6%，默认路径无代码回归；本会话绝对吞吐下降属会话/节点状态
差异。P2 QUIC 流控窗口原型（仓库外 `QSYNC_QUIC_WINDOW_MIB`，
100ms/0.01%/50gbit、16 GiB、N8 P32 inflight=2）对比窗口
32/8/32、64/16/64、128/32/128 MiB，measured 中位数
1294.4/1176.1/1171.3 MiB/s，放大窗口无收益（-9.1%/-9.5%）且内存与
UDP rcvbuf 错误增加；冻结 QUIC 调参，不新增 `--quic-window`，推荐
`--quic-connections 8 --parallel 32 --inflight-chunks 2`。显式高 BDP
调优用法已写入用户指南，默认值/`auto` 不变；C2 `O_DIRECT` 产品化
已完成（见下条 2026-12-25 C2 产品化），commit 流水线真实磁盘验证已
完成（见下条 2026-12-25 50GE 最小回归与 commit 流水线验证）。raw 归档
`experiments/results/m9-hb-50ge-p1-lan-ab-20261225/`、
`...-p1b-lan-32g-ab-20261225/`、`...-p2-quic-window-20261225/`。

2026-12-25 50GE 最小回归与 commit 流水线真实磁盘 A/B 完成（报告 §7.20）：
当前静态 musl 二进制（C2 产品化版本 SHA `1b46d6ed...`）5/5 measured
通过：LAN 默认 TCP 3191.0、LAN 调优 QUIC N8 P32 I2 1244.6、LAN 调优
TCP P16+BUF32 direct 回退 2846.6、WAN 调优 TCP D100/P001 2669.7、WAN
调优 QUIC D100/P001 1363.4 MiB/s；WAN 与 16h 基线一致，LAN 绝对值偏低
属本会话/单轮变化（P1/P1B A/B 已排除代码回归）。tmpfs direct 回退日志
`requested_write_mode=direct`、`effective_write_mode=buffered` 与告警
验证通过（`lan-direct` phase 因测试脚本未剥离 ANSI 颜色码被标失败，
属误报）。独立 NVMe 8 GiB commit 流水线 A/B（XFS/ext4、P8、
buffered/direct、warmup 1 + measured 3，current vs 同一 HEAD 仓库外
关闭流水线 control）32 行全部通过：buffered 模式 XFS 1944.3 vs 1436.7
（+35.3%）、ext4 1191.1 vs 1058.0（+12.6%）；direct 模式 XFS 6847.4 vs
6844.7（0.0%）、ext4 3351.1 vs 3326.3（+0.7%）；保留当前流水线，不
回退、不调参、不改默认 checkpoint。raw 归档
`experiments/results/m9-hb-50ge-r1-20261225/`、
`experiments/results/m9-nvme-pipeline-ab-20261225/`；后续 10GE
扩展/反向/老内核补全矩阵已于 2026-12-25/26 完成（见下条），50GE NVMe
存储到存储和 200GE 受环境限制暂不启动。

v0.9.0 发布说明见 `docs/release-notes-v0.9.0.md`（2026-12-25）：汇总
v0.3.0 之后进入产品的常驻 server（TCP/QUIC）、SSH/SOCKS5 数据通道、
`--tcp-socket-buffer`、`--write-mode direct`、接收端提交流水线和 bond
自适应流均衡；控制协议仍为 v3，帧格式、`.meta` 布局和续传语义未变，
默认 `--protocol auto`、`--write-mode buffered` 和一次性 server 路径不变。

10GE v0.9.0 混合内核补全矩阵完成（2026-12-25/26，报告
`experiments/reports/m9-hb-10ge.md` §10）：使用 v0.9.0 发布二进制
（SHA-256 `ef2dd8e9...`）、10 GiB 非周期随机 tmpfs 数据、一次性
`server --stdio` 默认参数和 `--write-mode buffered`；5.4.17 UEK（BBR）
与 3.10.0（CUBIC）混合内核对，远端后台连续队列约 15 小时 58 分，
10 个阶段共 **158 measured 全部 `rc=0`、size/SHA 通过，50 warmup 全部
`rc=0`、size 通过**（runner 仅对 measured 校验 SHA-256）；
未改产品代码或默认值。LAN 默认回归 TCP/`auto` 正向 1121.0/1121.2、
反向 1115.1/1114.6，QUIC N=1 正向 222.7、反向 226.5；LAN 扫描 TCP
P1/P32 正向 891.5/1121.1、反向 1086.7/1119.0，QUIC N4/N8 正向
500.0/609.5、反向 701.1/1080.4 MiB/s（正向多连接老内核接收端
`UdpRcvbufErrors` 2.58–3.52M，反向基本为 0）。WAN 正向 6 条件
TCP+BBR 202.9/188.4/128.8/97.2/85.7/56.2、QUIC N=1
169.9/142.6/108.4/97.3/83.1/58.8，`auto` 全部选 TCP+BBR（与 v0.3.0
基线一致，除 D200/P1 QUIC -6.5% 外差异在 ±4% 内）。WAN 反向 `auto`
全部选 QUIC（RTT 102/202 ms、握手丢包 0），`quic`/`auto` 为
147.8/144.6、146.4/144.8、124.6/124.0、111.6/111.3、81.8/82.3、
65.6/65.6 MiB/s；老内核 CUBIC 反向快速点 D100/P001 135.5、D200/P001
64.6，慢速点 D100/P01 8.4、D100/P1 1.8、D200/P01 5.6、D200/P1 1.0
MiB/s（1% 丢包下约为 QUIC 的 1/65–1/69）。raw 归档
`experiments/results/m9-hb-10ge-v090-20261225/`（`SHA256SUMS` 通过；
配置 `experiments/configs/m9-hb-10ge-v090.json`）；测试后两端
`/dev/shm` 和临时文件已清理。

10GE v0.9.0 收尾验证完成（2026-12-26，报告 `experiments/reports/m9-hb-10ge.md`
§11）：在 10GE 环境下线前用 v0.9.0 发布二进制完成三阶段（约 27 分 18 秒，
全部 `rc=0`）：(1) 常驻 server 最小回归 11 measured + 11 warmup（LAN 正反向
`tcp/quic/auto`、WAN 正向 D100/P01 `tcp/quic/auto`、WAN 反向
`quic/auto`；measured 全部 `rc=0`、size/SHA 通过，吞吐相对一次性
-2.1%～+1.8%，`auto` 选择一致）；(2) SSH/SOCKS5：`--data-path ssh`
1 GiB 165.1 MiB/s，本机 OpenSSH `ssh -N -D` 真实 SOCKS5 代理 1 GiB
162.7 MiB/s，SOCKS5 24.4% 时 kill -9 后续传复用 8 chunks、166.8 MiB/s，
均 SHA 通过；(3) iptables：接收端临时 DROP `41011:41020`（限发送端源地址）
时 `--data-path direct` 返回 rc=4 超时、`--data-path auto` 回退 SSH 成功
165.6 MiB/s、允许端口 41200 直连 1115.3 MiB/s，规则已删除且
`iptables -S INPUT` 与基线一致。未做/受限：双端新内核 10GE（老内核节点
仅 3.10）、跨机 IPv6（仅 link-local）、SOCKS5 认证/远端/异常/独立代理
基准、硬件防火墙/云安全组；10GE CUBIC 慢速点保持 n=1。raw 归档
`experiments/results/m9-hb-10ge-v090-closing-20261226/`（101 文件，
`SHA256SUMS` 通过）；仓库归档入口
`experiments/configs/m9-hb-10ge-v090-closing.json` 与
`experiments/scripts/run_m9_hb_closing.py`（原始合并配置和队列包装脚本
仍在 raw；仓库脚本的 SSH 隧道检测同时识别 `data_path=Ssh`）；两端
`/dev/shm` 已清理，旧 `/tmp/qsync-hb-HB10-*` 临时文件未动。

50GE LAN 性能优化阶段完成（2026-12-22）：profiling、tmpfs 微基准、
8/32 GiB 磁盘与 tmpfs 写路径、checkpoint 对照、本地存储评估和传输层
自适应 bond 流均衡（raw 见 `m9-hb-50ge-perfdiag-20261221/`、
`m9-hb-50ge-perfdiag-20261221-prof/`、`m9-hb-50ge-perfbench-20261222/`、
`m9-hb-50ge-diskopt-20261222/`、`m9-hb-50ge-diskopt2-20261222/`、
`m9-hb-50ge-balance-20261222/`）。profiling 确认 tmpfs 端到端固定开销
是 `prepare` 对 32 GiB `fallocate` 预分配（7.7–10.7 s），高并行瓶颈是
接收端同 inode 并发 `pwrite` 争用（`write_data` P16/P32 占 worker 时间
约 79%/90%，接收端 sys CPU 随 P 增长），commit 仅 0.26–0.61 s；4 GiB
微基准显示同文件 pwrite 平台 3.5–3.7 GiB/s、独立文件 7.5–8.2 GiB/s、
mmap memcpy T8–16 10.4–10.8 GiB/s，sparse/MAP_POPULATE 无净收益。
实验中曾加入 `crates/qsync-core/src/fileio.rs`/`receiver.rs` mmap 写路径
（`.part` 预分配且 `parallel>1`）；该写路径只对 tmpfs/高速页缓存有收益，
对 ext4 回退 6–9%，未验证 NVMe，随后已移除并恢复 `pwrite`。保留
`crates/qsync/src/flow_balance.rs`/`client.rs`
直连 TCP bond 自适应流均衡（`layer3+4`/未知策略按源端口探测选择，
`layer2+3`/`layer2` 等策略检测后回退）。32 GiB tmpfs 均衡
基线/均衡对比（各 21 measured + 5 warmup，全部 `rc=0`/size、run1 SHA
通过）：FWD-F8 4589.6→4881.2、P16 5023.8→5234.2、REV-P8 3465.9→4382.0
MiB/s（+6.4%/+4.2%/+26.4%），slave 占比稳定约 50/50；P16 约 iperf3
基线 5616.7 MiB/s 的 93%。当前测试节点磁盘写仅 0.4–0.6 GB/s、无本地
NVMe，不适合 50GE 存储到存储测试，后续需 NVMe 节点；checkpoint
cp16/cp64 交错重复等环境专项暂不启动；commit 等待与下一 chunk 重叠的
通用流水线原型已实现（`receiver.rs`，2026-12-22；仅 loopback 测试，
未做 50GE 实测，默认 checkpoint 不变）；`flow_balance` 最小安全回退
验证已补单测（2026-12-22，生产路径行为不变），不扩展 LAG 策略。
基于已有 50GE raw 的只读通用瓶颈提取（2026-12-22，报告 §7.5）确认：
接收端同 inode 并发 `pwrite` 争用（慢盘掩盖、NVMe 待验证）、真实存储
`fdatasync`/checkpoint 串行成本（证据有限，commit 流水线待磁盘验证）、
QUIC 用户态与多连接接收缓冲为通用候选；tmpfs `fallocate` 为环境特有且
sparse 更慢，保留预分配；均衡数据基于 mmap 候选二进制，不代表 `pwrite`
产品路径。
独立 NVMe 路径最小验证（2026-12-22，报告 §7.6）完成：单机 loopback
（2×NVMe RAID0 + XFS 目标、tmpfs 源、8 GiB）确认同 inode `pwrite`
争用在 NVMe/XFS 上复现（同文件约 2.2 GiB/s 平台 vs 独立文件
14.5–19.6 GiB/s；qsync P8 1847.0 > P16 1774.9 MiB/s，接收端 sys CPU
6.67→65.11 s、user CPU 基本不变）；8 GiB kill -9 续传（151 chunks 续传、
SHA-256 一致、无 sidecar）和提交不变量通过；XFS fallocate 近零开销，
16 MiB `fdatasync` 中位约 4.05 ms；保留预分配、不采用 mmap，不改默认值
或产品代码。结论只代表单机 NVMe RAID0/XFS，不涉及 50GE 网络。
接收端写路径优化方案（2026-12-22，`docs/write-path-optimization.md`）
整理现状 `pwrite`、单写者/写合并、同 inode 直接 I/O 探测、多分片暂存+
最终原子合并等候选及 Phase 0 微基准/验证门槛。Phase 0（2026-12-22，
报告 §7.7）完成：同 inode `O_DIRECT` T1–T16 约 6.7–7.0 GiB/s（独立
文件 direct 约 6.6–7.2 GiB/s，buffered 同文件约 2.2 GiB/s），sys CPU
T16 25.73→0.29 s；16 MiB checkpoint `fdatasync` 中位 0.04 ms（XFS）/
0.13 ms（ext4）；ext4 支持直接 I/O，tmpfs 返回 EINVAL 需回退；尾块
buffered 回退/对齐填充+`ftruncate` 均通过。分片 S=8 buffered 写入约
15.6 GiB/s 但分片 `fdatasync` 吞吐约 3.5–3.9 GiB/s；XFS 合并
reflink/`copy_file_range` 近零成本，ext4/tmpfs 需真实拷贝和约 2×
临时空间。Phase 0 判定 C2 优先进入 Phase 1 原型、C3 保留回退；
随后实现 C1 单写者/写合并原型（默认仍 buffered，仅
`QSYNC_WRITE_MODE=c1` 原型开关启用，C1 单测/loopback 通过）。
2026-12-23 在 50GE tmpfs 完成 32 GiB C1 A/B（P4/P8/P16/P32 正向 +
REV P8，repeat 3；raw 见
`experiments/results/m9-hb-50ge-c1-20261223/`）：全部 `rc=0`/size/SHA
通过，但相对默认 buffered 回退 38.7%–46.7%，吞吐不随并行度扩展；
判定 C1 不进入默认路径、不优先调优，原型于 2026-12-25 移除。
C2 同 inode 对齐 `O_DIRECT` 原型（2026-12-23，默认仍 buffered，仅
`QSYNC_WRITE_MODE=c2` 启用）并完成验证：8 GiB loopback、
warmup 1 + measured 3、run1 SHA，NVMe/XFS 的 P4/P8/P16 由
1703.8/1822.4/1748.6 升至 6418.0/6962.7/6846.5 MiB/s
（+276.7%/+282.0%/+291.5%），P1 1147.2→1150.6；同节点 NVMe/ext4
由 1204.8/1223.2/1123.8 升至 3365.3/3353.1/3350.4 MiB/s
（+179.3%/+174.1%/+198.1%）；接收端 sys CPU 大幅下降，server RSS
增加约 parallel×1 MiB；XFS/ext4 `kill -9` 续传（跳过已提交 112/59
chunks）、SHA、无 sidecar 和 direct fd 通过。50GE tmpfs 8 GiB 回归
（FWD P4/P8/P16 + REV P8）自动回退 C0，与 buffered 差异
-0.3%–+1.2%，无可见退化。判定 C2 原型在已测 NVMe 环境显著正收益且
tmpfs 无可见回退，但慢盘/网络 FS 兼容未覆盖；当时保留 opt-in（raw
见 `experiments/results/m9-nvme-c2-20261223/`、
`experiments/results/m9-nvme-c2-ext4-20261223/`、
`experiments/results/m9-hb-50ge-c2-regress-20261223/`）。
2026-12-25 C2 产品化为 `--write-mode buffered|direct`（默认 buffered），
移除 `QSYNC_WRITE_MODE` 与 C1 原型（`QueuedWriter`、单写者开销/
常量/测试），C3 不启动；`send --write-mode direct` 透传一次性 server，
常驻 server 启动时固定且 `send --server-socket` 拒绝非默认值；
`ReceiverStats.write_mode` 与日志记录实际生效模式；协议、meta 布局、
checkpoint/续传语义和默认值均未改。产品路径验证通过（8 GiB：NVMe/XFS
direct 相对 buffered +229.7%–248.1%，NVMe/ext4 +179.1%–206.4%，tmpfs
自动回退且 -0.0%；一次性 smoke、常驻参数固定与拒绝检查、XFS/ext4
kill -9 续传通过），见 50GE 报告 §7.19，raw 见
`experiments/results/m9-nvme-c2-product-20261225/`。
Phase 0 raw 见 `experiments/results/m9-write-path-phase0-20261222/`。
协议、默认并行度和 `auto` 策略未改；fmt/clippy/workspace 测试通过
（217 测试）。
详见 `experiments/reports/m9-hb-50ge.md` §7。
**50GE 实验矩阵状态（2026-12-25）**：默认 WAN 6 条件正式矩阵
（54+18）、当前二进制 LAN 全量回归（39+13）、调优 TCP/QUIC 6 条件矩阵
（各 36+12）和 opt7 小矩阵（18+6）共 183 measured + 61 warmup 全部通过
（raw 见 `experiments/results/m9-hb-50ge-wan-16h-20261224/`，报告 §7.17）；
2026-12-25 最小验证 P1/P1B（LAN 回归 A/B，未复现 QUIC N8/N16 下降）
与 P2（QUIC 流控窗口 64/128 MiB 无收益，冻结 QUIC 调参）完成，显式
高 BDP 调优用法已写入用户指南（报告 §7.18）；2026-12-25 C2 同 inode
对齐 `O_DIRECT` 写路径产品化为显式 `--write-mode buffered|direct`
（默认 buffered），C1 单写者原型和 `QSYNC_WRITE_MODE` 移除，协议/meta/
默认值不变（报告 §7.19）；2026-12-25 50GE 最小回归与 commit 流水线
真实磁盘 A/B 完成（5/5 measured 通过、WAN 与 16h 基线一致、tmpfs
direct 回退日志验证通过；buffered XFS +35.3%、ext4 +12.6%，direct
0.0%/+0.7%，保留流水线，报告 §7.20；raw 见
`experiments/results/m9-hb-50ge-r1-20261225/`、
`experiments/results/m9-nvme-pipeline-ab-20261225/`）；
50GE NVMe 存储到存储矩阵因当前节点无本地 NVMe 未做（独立 NVMe 单机路径
最小验证已完成）；10GE 扩展/反向/老内核补全矩阵已完成（2026-12-25/26，
v0.9.0，158 measured + 50 warmup 全部通过，raw 见
`experiments/results/m9-hb-10ge-v090-20261225/`）；
50GE/LAG/NVMe/多常驻 server 并发等环境专项暂不启动（见
`docs/roadmap.md` §10.5）；默认值/`auto` 保持不变。

M4/M5 已知限制：

- 数据面目前是每连接一个阻塞线程，控制面也是 std 阻塞 I/O；尚未按 spec §4
  使用 Tokio 任务。M5 容器基线没有显示阻塞线程是瓶颈；不要在没有 profiling
  的情况下重写。
- `--memory-limit` 执行 `min(user_limit, MemAvailable×20%, 1 GiB)` 预算检查，
  但不按预算动态扩缩 buffer；每连接固定 1 MiB 帧缓冲 + 64 KiB 读缓冲。
- ACK 丢失用过期 sender bitmap 模拟；真实二进制 e2e 已覆盖 rename 前和
  rename 后删 meta 前两种崩溃残局，但未在产品二进制里加入进程级 failpoint。
- 真实 SSH、真实 SSH kill -9 续传、物理 10GE 和真实跨机 10 GiB 已验证；
  NAT/防火墙已在 Linux 容器 router 上验证，2026-12-26 另在 10GE 双机用接收端
  iptables 验证端口段阻断/放行与 `auto` 回退；物理硬件防火墙或云安全组仍未验证。
- 静态 musl/CentOS 7 兼容性仍使用 `SYS_renameat2` 直接 syscall；`ENOSYS` 时
  回退 `hard_link` + `unlink`（同目录、同文件系统）。不要改回
  `libc::renameat2`，否则老 glibc/musl 链接失败。
- 每 chunk 阻塞 ACK 的提交模型在容器基线上未显示为 10 GiB 瓶颈；物理网卡上再
  评估批量 ACK。
- 目标部署平台为 Rocky Linux 9+（内核 5.14+）；CentOS 7 仅作历史验证。
  WAN 场景必须启用 BBR；CUBIC 在 0.1% 丢包下吞吐低一个数量级（M7 报告）。
- IPv6 双栈只在 loopback e2e 验证；跨机 IPv6 路径和防火墙场景尚未实测。
- `--data-path ssh` 已通过 fake SSH e2e、真实 OpenSSH 容器和跨机 10GE 验证
  （2026-12-22：显式隧道、`auto` 回退、SSH config 别名、`ProxyJump`、
  `AllowTcpForwarding` 禁用错误路径、1 GiB kill -9 续传和跨机 10 GiB 传输
  通过）；2026-12-26 接收端 iptables 端口段与 `auto` 回退验证通过（物理
  硬件防火墙/云安全组未验证）。隧道只支持 TCP（`AllowTcpForwarding` 必须开启），复用现有 sshd
  端口、不新增 SSH 服务端端口，禁用压缩，Linux 上用 `PR_SET_PDEATHSIG`
  清理异常退出的 `ssh -N`；默认 `--ssh-carriers auto` 使用最多 3 条固定
  `ssh -N -L` 多隧道（`--ssh-carriers 1` 保持单隧道；额外隧道失败降级，
  主/额外启动失败最多重试 3 次；不做运行时替换/重连），吞吐低于直连；
  不做 UDP/QUIC 隧道、stdio 复用、`--data-host` 或 NAT 打洞。真实 OpenSSH
  多隧道实机验证待执行。
- 自动回退只在零条直连 TCP 连接建立成功时触发；部分直连连接已建立后失败
  不会混用隧道，直接报错，重跑命令按 `.part`/`.meta` 续传。
- `--data-path socks5` 已通过 fake SOCKS5 e2e 和 2026-12-26 10GE 收尾验证
  （本机 OpenSSH `ssh -N -D` 无认证代理，1 GiB 162.7 MiB/s、SHA 通过；
  kill -9 后续传复用 8 chunks、166.8 MiB/s）；用户名/密码认证、远端代理、
  代理异常、跨机 10 GiB 和独立代理性能基准待执行。只支持 SOCKS5 TCP
  `CONNECT`，不做 UDP ASSOCIATE/QUIC/UDP；SOCKS5 不加密，代理到数据端口
  的可达性和出口拥塞控制由用户/代理负责。
- 常驻 server 的 TCP/QUIC 路径均已通过 fake SSH e2e 和真实 OpenSSH 跨机
  10 GiB 验证（QUIC 约 212–230 MiB/s）；每会话 QUIC endpoint 创建/清理开销
  已实测（N=1 创建约 0.8 ms，N=16 约 3.5–6.0 ms），相对 10 GiB 传输可忽略。
  node-agent 托管、多实例待验证；与一次性 server 的完整 10GE 对照已完成
  且吞吐无显著差异（但常驻端 HEAD 与一次性参照 v0.3.0 二进制不同）。
  只支持串行会话，不做并发/排队或控制面用户鉴权；`--start` 后台日志丢弃。
- 高带宽测试已完成 10GE LAN 双向、WAN 正向（新内核 5.4/BBR 发送端）、
  10GE 常驻对照、10GE v0.9.0 混合内核补全矩阵（WAN 反向/老内核 CUBIC、
  LAN 扩展扫描，158 measured + 50 warmup 全部通过，2026-12-25/26）、
  10GE v0.9.0 收尾验证（常驻 server 最小回归、SSH/SOCKS5 实路径与
  iptables 端口段，2026-12-26）、
  50GE LAN（32 GiB，常驻单 server 多连接，39/39 正式
  测量通过）、50GE netem 可行性 v2、接收端可行性诊断与 TX 突发丢包
  定位（2026-12-21）：GSO 流量下 qdisc 可承载约 50Gbps；源端口均衡
  流 + UDP GRO 的无 netem 接收基线达到 47.0Gbps（约 48.4Gbps wire）、
  0–0.002% 丢包；txdiag 将发送侧突发丢包定位为 A bond slave 叶子
  `fq_codel` 的 CoDel AQM（bigfq 无效，`aqmoff`/`pfifo` 叶子可消除），
  逐项账目闭合；剩余为 netem 0.01% 的 GSO 46 分段粒度丢包和 B
  `rx_discards_phy`（0.014–0.019%，baseline 0.037–0.076%）。2026-12-24
  完成 50GE WAN 仿真 6 条件基线（`pfifo` leaf、ring 1024、预热；
  100/200ms × 0.01%/0.1%/1% 均可运行，总丢包约为 netem 注入 + B 端
  约 0.003%–0.018% PHY 底噪，max gap 46/92/138，残差 0 到 -184 段）；
  PHY 底噪和 GSO 粒度作为环境限制单列，不继续做 NIC 专项调参；qsync
  产品路径 1 GiB/32 GiB 烟测通过（32 GiB `auto` 选 TCP+BBR，
  `205.7 MiB/s`），正式前向矩阵已启动并按计划中止（`m9-hb-50ge-wan.json`，
  保留 20 行 measured partial raw，转入单轮优化探索）；随后完成 8 GiB
  TCP `--tcp-socket-buffer 32MiB` 小覆盖（P16 100ms/0.01% 2086.8
  MiB/s）和 QUIC 32 GiB 稳态探索（N4/N8 988.2/1110.0 MiB/s，N8
  相对 N4 仅 +12.3%、次线性）；`--inflight-chunks 2` 使 N8
  升至 1346.9 MiB/s（+21.3%），但 N8 接收端 CPU 约 7 核、RSS 约
  410 MiB、UDP rcvbuf 错误 2345。WAN 反向/老内核
  CUBIC、10GE 扩展扫描（QUIC N=4/8、TCP
  parallel=8/32）、200GE 和 50GE WAN 正式结果未完成（2026-12-24 16 小时
  矩阵随后补齐 50GE WAN 默认/调优正式矩阵与 LAN 全量回归，见 50GE 报告
  §7.17；WAN 反向/老内核 CUBIC、10GE 扩展和 200GE 仍未做；其中 10GE
  扩展/反向/老内核 CUBIC 已于 2026-12-25/26 由 v0.9.0 补全矩阵覆盖）。
  50GE 初测显示
  正向 TCP 受 LACP slave 偏斜、单连接
  约 1 GiB/s 和接收端扩展限制，未达 50GE 线速；后续优化需先做接收端
  profiling，不改默认值。
  2026-12-22 已完成 50GE LAN profiling、mmap 写路径实验（随后因普通
  磁盘回退移除，恢复 pwrite）、磁盘/tmpfs 和 checkpoint 对照及 bond
  自适应流均衡（均衡后 P16 中位 5234.2 MiB/s、REV-P8 +26.4%，slave
  约 50/50）；2026-12-24 16 小时矩阵已补齐 WAN 正式矩阵与 LAN 全量回归
  （报告 §7.17）；50GE NVMe 存储到存储矩阵未做（独立 NVMe
  单机路径最小验证已完成，环境专项暂不启动）；
  当前节点存储仅约 0.4–0.6 GB/s 写、无本地 NVMe，50GE 存储到存储测试
  需换 NVMe 节点；checkpoint 交错重复等环境调参暂缓。
  一次性基线使用 v0.3.0 一次性 `server --stdio`，常驻对照与 50GE
  使用 HEAD 常驻 server；50GE/200GE 需独立 bond 和 netem 可行性验证。
- QUIC 产品路径：P1 后默认 8 MiB chunk/inflight1；T1/T2 后 10GE LAN
  约 227（未调 rmem_max 时约 200–206；老内核 LAN 139–145）vs TCP
  约 1121（`auto` 仍选 TCP）；10 GiB WAN 新内核 103.3 vs TCP+BBR
  110.0（93.9%，Q-G2 通过），老内核 110.4 vs CUBIC 7.9（14.0×）。
  剩余慢因主要是单连接约 227 MiB/s、quinn BBR/TLS 和 4+ stream 的
  UDP 接收缓冲；checkpoint 屏障和每帧复制已修复。D2 多连接产品路径
  10GE LAN 新内核接收端 N=8 921.6（10 GiB 1069.6–1079.9，抽验 SHA 通过），
  老内核 3.10 接收端 500.7（inflight4 568.8）；老内核 1 Gbps N=4
  103.0。D3 复测 10GE LAN 新内核 10 GiB N=8 1076.0，老内核 3.10
  519–537（inflight4 588）；老内核 1 Gbps 10 GiB N=4 为 104.2
  （N=1 的 94.9%，边界），10 GiB 保守取 N=2。老内核接收端的 UDP
  栈是 LAN N=8 的上限。慢因分析见 `docs/quic-data-plane.md` §12.2，
  多连接结果见 §13，默认仍 1 连接。

## 4. 构建与测试

宿主机不一定安装 Rust。优先使用已有 Docker 工具镜像 `qsync-builder-tools:dev`。
`rust-toolchain.toml` 已固定 `1.100.1`；镜像未默认安装 rustfmt/clippy，因此
Docker 命令仍显式设置 `RUSTUP_TOOLCHAIN=1.100.1`。

```bash
# 格式检查
docker run --rm -e RUSTUP_TOOLCHAIN=1.100.1 \
  -v "$PWD:/src" -w /src qsync-builder-tools:dev \
  cargo fmt --all -- --check

# clippy + 测试
docker run --rm -e RUSTUP_TOOLCHAIN=1.100.1 \
  -e CARGO_TARGET_DIR=/target \
  -v "$PWD:/src" -v qsync-target:/target -w /src qsync-builder-tools:dev \
  cargo clippy --workspace --all-targets -- -D warnings

docker run --rm -e RUSTUP_TOOLCHAIN=1.100.1 \
  -e CARGO_TARGET_DIR=/target \
  -v "$PWD:/src" -v qsync-target:/target -w /src qsync-builder-tools:dev \
  cargo test --workspace
```

Docker 原型/生产镜像：

```bash
docker build --target proto-runtime -t qsync-proto:dev .
docker build --target m3-runtime -t qsync-m3:dev .
docker build --target m5-runtime -t qsync-m5:dev .
docker build --target runtime -t qsync:dev .
```

构建需要代理时，给 builder 传 `HTTP_PROXY`/`HTTPS_PROXY` 构建参数；代理不应进入
运行镜像。

Python 实验脚本使用隔离模式：

```bash
python3 -I experiments/scripts/run_m3_resume.py \
  experiments/configs/m3-resume.json --skip-build
```

## 5. 协议与 checkpoint 不变量

- 数据帧头固定 56 B；最大 payload 1 MiB；未显式指定时 chunk 默认 TCP
  16 MiB、QUIC 8 MiB。
- 帧 checksum 是 `BLAKE3-256(payload)`；chunk 哈希由该 chunk 各帧的 32 B checksum
  顺序增量计算，不要对同一份 payload 做第二次全量哈希。
- 默认每连接最多 2 个未 commit chunk（TCP；QUIC 默认 1，CLI 可配 1～8）；
  不要无界预读或整 chunk 缓冲。
- 接收端只有在 `fdatasync(.part)` 和 meta 持久化都完成后，才能发送
  `ACK_COMMIT`。顺序必须是：数据同步 → meta 持久化（追加日志或压缩快照）
  → 内存 bitmap/hash 更新 → ACK。
- `.meta` v2 常规提交只追加增量日志，不得重写全量快照；日志校验/回放、
  压缩阈值、尾部截断与中间损坏规则、v1 迁移和旧版本拒绝语义以
  `docs/v0.1-implementation-spec.md` §8.2/§8.5 和
  `docs/checkpoint-meta-optimization.md` 为准；不得把 meta 放到目标目录外的
  `/dev/shm` 等非持久位置，也不得新增 `.meta.log` 等 sidecar 文件。
- 最终提交：强制提交全部 pending → fsync `.part` → rename → fsync 目录 →
  删除 `.meta` → 再次 fsync 目录。
- 无 `--overwrite` 的最终 rename 在 `renameat2` 返回 `ENOSYS` 时回退
  `hard_link` + `unlink`；两者同名同 inode 的崩溃残局必须按“已提交完成”
  清理 `.part`。
- 已提交 chunk 再次到达时必须幂等：不重写数据，仍回 ACK。
- 默认 `qsync send` 通过 SSH 启动一次性 `qsync server --stdio`；server 完成后
  退出。可选常驻 server 支持 `--transport tcp|quic|both`，仅通过权限 0600
  本机 Unix socket 控制，串行会话且不新增控制面鉴权；每会话独立创建并
  释放数据面 endpoint，不跨会话复用 QUIC endpoint；不要引入并发会话或
  node-agent 内部协议。node-agent 只提供 SSH 入口，不自定义代理数据面。
  默认数据面直连 qsync server；`--data-path ssh`/`auto` 回退只使用 OpenSSH
  TCP 端口转发，`--data-path socks5` 只使用外部 SOCKS5 TCP `CONNECT`，
  均不改变控制协议、帧格式或恢复语义。send SSH 多隧道由 `--ssh-carriers`
  在启动时决定（上限 3、默认 `auto = min(3, parallel)`；显式 N 须
  `N <= parallel`），在收到 `Ready.tcp_port` 后为 ssh/auto 回退启动 N 条
  独立 `ssh -N -L`，`parallel` 条流按 `i % N` 轮询；不得为此修改
  `qsync-core`、控制协议 v3、帧、server 或隐藏 sender，也不做运行时增删/
  替换隧道；`--ssh-carriers 1` 保持单隧道兼容。
- SSH pull 接收（`qsync receive`）复用控制协议 v3 和独立数据面：默认
  `--data-path ssh` 由接收端发起 SSH 并绑定 loopback listener，源端 sshd 以
  `-R` 反向转发 TCP；`direct`/`auto` 可配置接收端监听地址并使用现有
  `Ready.quic` 证书 pin 和直连 TCP/QUIC 栈（auto 零直连成功才回退 SSH TCP，
  QUIC 只走直连）。不得把数据混入 SSH stdio，不得信任远端
  `FileInfo.dest_path`/`overwrite`（使用本地目标与本地 `--overwrite`），
  默认 ssh 路径源端 sshd 需允许 remote forwarding；不改变帧、checkpoint 和
  续传语义。固定反向 SSH 多承载由 `--ssh-carriers` 在启动时决定（上限 3、
  默认 `auto = min(3, parallel)`），额外承载各自独立 `ssh -N -R`，隐藏
  sender 重复 `--connect` 按 `i % N` 轮询 `parallel` 条流；不得为此修改
  `qsync-core` 数据流/动态 accept 或扩展控制协议，也不做运行时增删承载。
- 带宽限制（`--bw-limit`）只在发送端数据面公共路径实现：所有 worker/
  stream/QUIC 连接共享同一限速器，按 CHUNK_DATA payload 字节与 1 MiB 帧
  粒度计费；不得为 TCP/QUIC/各数据路径分别实现或修改帧格式/协议；不得把
  限速加到控制通道、接收端写盘/ACK 或 `server` 参数；`receive` 必须把参数
  转发给远端 sender；限速等待必须可由 worker 错误/取消唤醒；`SenderOptions`
  必须拒绝零速率，统计耗时包含首帧限速等待；未设置时必须保持零额外等待/锁。
- 续传必须校验 meta 的 magic/version/长度/checksum/源身份；不匹配时拒绝或由
  `--overwrite` 显式清理。v2 日志回放遵循 `seq` 连续、记录内 chunk 不重复、
  越界/冲突报错、已提交同 hash 幂等；尾部恢复只允许截断无有效后续记录的
  未完成尾部。
- 修改协议常量、meta 布局或恢复语义时，同步更新 `docs/v0.1-implementation-spec.md`、
  测试和相关实验报告。

## 6. 代码风格

- Rust edition 2024；workspace MSRV 1.85；不要使用高于 MSRV 的 API。
- 许可证为 MIT。
- 代码注释用英文，文档用中文；用户沟通用中文，先给结论。
- 优先 `std` 和已有依赖；新增依赖必须有明确理由。
- 错误处理用 `Result`，不要用 `unwrap` 处理外部输入或 I/O 路径。
- 保持内存有界：每个 worker 只持有固定大小 buffer，不持有整个 chunk。
- 性能相关改动必须有实验或明确瓶颈依据；不要凭感觉改默认值。
- 非平凡改动先列步骤并等待用户确认。

## 7. 实验与测试数据

- `experiments/configs/`、`experiments/scripts/`、`experiments/reports/` 入库。
- `experiments/results/`、`testdata/` 中的大文件、`target/`、`tmp/`、Python
  `__pycache__` 不入库。
- 实验前跑一次丢弃的 warm-up；协议/校验开销用 tmpfs 隔离；磁盘实验只做端到端
  验证。
- M1/M2 的全零测试数据只适合吞吐测量。M3 的续传/位置校验必须使用非零随机数据，
  因为全零文件的每个 chunk 哈希相同，无法发现 chunk 位置错误。
- 实验报告记录 config、raw results 路径、host、命令、中位数/min/max 和结论。

## 8. Git 与工作区

- 用户自己管理暂存区和提交；代理不得执行 `git add`、`git commit`、`git reset`、
  `git restore`、`git push`，也不得修改 `.git/config` 或 remote。
- 只读查询允许：`git status`、`git log`、`git diff`、`git remote -v`。
- 不删除或改写用户的测试数据、实验原始结果或未提交文件，除非用户明确要求。
- 仓库使用 SSH 方式推送到 GitHub：`git@github.com:kaichao/qsync.git`。

## 9. M5 基线与收尾检查

1. `cargo fmt --all -- --check`、clippy、workspace 测试保持通过。
2. 真实二进制 loopback 测试（`crates/qsync/tests/e2e.rs`）保持通过，包括
   `--port-range` 测试。
3. 先用真实 SSH 和 1 GiB 验证功能，再跑 10 GiB；不要用 debug 数据当性能结论。
4. 记录 host/kernel/CPU/NIC/disk、构建类型和命令，区分协议开销与磁盘/网络开销。
5. 任何 Tokio 化、批量 ACK 或缓冲区改动都必须有 profiling 依据，并同步更新
   `docs/v0.1-implementation-spec.md` 和 M4/M5 报告。
6. 物理网卡基线必须使用真实跨机路径；Docker bridge 结果不能代替物理网卡结论。
7. M5 收尾已包含容器 NAT/防火墙和 ACK-loss/rename 故障测试；发布前仍需在
   目标部署的防火墙或安全组上做一次真实端口段验证。

## 10. 文档分工

- `README.md`：最短入口，不展开协议和实验细节。
- `docs/user-guide.md`：用户操作、容器部署、续传、防火墙/NAT 和故障排查。
- `docs/roadmap.md`：当前缺口、M6 计划、部署边界和功能取舍。
- `docs/v0.1-implementation-spec.md`：协议、CLI、meta/checkpoint 和验收标准。
- `docs/project-layout.md`：仓库结构、依赖方向和多阶段规则。
- `experiments/reports/`：实验证据和结论，不是用户指南。
- 不新增 `install`/`quickstart`/`container`/`faq` 等碎片文档；相关内容并入
  README 或用户指南。
- `docs/persistent-server.md`：常驻 server（TCP/QUIC）的 CLI、控制 socket、
  串行会话、QUIC 改造设计、安全和待验证项。
