# qsync 路线图与决策记录

> 状态：M1～M6 已完成；v0.1.0 和 v0.1.1 已发布；M7 WAN 实验（CUBIC vs BBR）
> 完成；M8 QUIC 评估完成（仅老内核 WAN 条件化候选）；M9 QUIC 数据面
> Q0-Q5 完成（2026-12-13）：Q-G1 通过；P1 将 QUIC 默认设为 8 MiB
> chunk/inflight1，并用 UDP 缓冲与零拷贝写路径优化后，10 GiB Q-G2 达
> 93.9%（103.3 vs TCP+BBR 110.0），
> 默认参数通过 85% 门槛；`auto` 在 LAN/新内核继续选 TCP；v0.2.0 已于
> 2026-12-13 发布；P4 多连接 QUIC D1 原型完成（2026-12-13）；
> D2 产品集成完成（2026-12-14），协议 v3、`--quic-connections` 和
> `--quic-udp-buffer` 进入产品，默认仍 1 连接。D3 发布验证完成
> （2026-12-14）：D-G1 通过，D-G2 主矩阵通过（10 GiB N=4 为 94.9%
> 边界）；10GE LAN 新内核接收端 10 GiB N=8 为 1076.0 MiB/s，老内核
> 3.10 接收端 519–537（inflight 4 588）。v0.3.0 已于 2026-12-14
> 发布（多连接 QUIC，控制协议 v3，默认 1 连接）。v0.9.0 已于 2026-12-25
> 发布（常驻 server TCP/QUIC、SSH/SOCKS5 数据通道、显式高 BDP 调优、
> `--write-mode direct`、接收端提交流水线和 bond 自适应流均衡；控制协议
> 仍为 v3，见 `docs/release-notes-v0.9.0.md`）。v0.3.0 后的后续工作
> 按 §10 执行：先做 W1（10G WAN profiling），P6 条件启动，P5 挂起至
> 100G 目标明确。W1-0 已完成（2026-12-14）：v0.3.0 10G WAN 10 GiB
> N=16 产品基线 325.3 MiB/s，接收端锁/Futex 约 38.2%、UDP 接收缓冲
> 错误约 1.06–1.18M。W1-1 完成（2026-12-14/15）：接收端锁/Futex
> 主因是 musl malloc/free 锁竞争；mimalloc/jemalloc 将 N=16 提升约
> 5–7% 至 367–375 MiB/s，未达 W1-2 门槛 447.7 MiB/s；通用回归中
> 10G WAN N=8 回退约 8–10%，TCP/1 Gbps WAN 无吞吐收益且 CPU/RSS
> 上升。按 W1-2 停止分配器替换方向，不改默认。P6（W2）主 A/B
> 完成（2026-12-15）：10G WAN 10 GiB N=1/4/8 统一原型 harness 下
> quinn BBRv1 中位数 122.1/281.8/343.0 MiB/s，noq BBRv3 为
> 96.6/201.7/243.8（回退约 21–29%），s2n BBRv2 为
> 98.0/195.5/0/3 成功（N=8 失败，回退约 20–31%），主门槛未通过；
> 停止 P6，继续 quinn，不改默认、不启动 P5。SSH 数据通道保底实现完成
> （2026-12-15）：`--data-path auto|direct|ssh`，独立 `ssh -N -L` TCP 转发
> 回退，控制协议不变；自动化 e2e 通过，真实 OpenSSH 容器和跨机 10GE 验证
> 完成（2026-12-22：显式隧道、`auto` 回退、SSH config 别名、`ProxyJump`、
> `AllowTcpForwarding` 禁用错误路径、1 GiB kill -9 续传和跨机 10 GiB 传输
> 通过）；2026-12-26 在 10GE 双机用接收端 iptables 完成端口段阻断/`auto`
> 回退/放行验证（物理硬件防火墙/云安全组未验证）。方案评审（2026-12-22）
> 确定继续采用独立 `ssh -N -L`
> 隧道，不复用控制 SSH stdio、不需要新增 SSH 服务端端口，隧道禁用压缩、
> Linux 上用 `PR_SET_PDEATHSIG` 清理异常退出子进程，按可达性保底定位；
> 2027-01-02 实现 send 固定最多 3 条独立 `ssh -N -L` 多隧道
> （`--ssh-carriers auto|1|2|3`，默认 `auto = min(3, parallel)`，按
> `i % N` 轮询数据流，额外隧道失败降级，见
> [ssh-data-channel.md](ssh-data-channel.md) §10）。
> SOCKS5 TCP 数据通道实现完成（2026-12-15）：
> `--data-path socks5` + `--socks5`，外部 SOCKS5 `CONNECT`（可选 RFC 1929
> 认证），强制 TCP、控制协议不变；fake SOCKS5 e2e 通过；2026-12-26 用
> 本机 OpenSSH `ssh -N -D` 真实 SOCKS5 代理完成 1 GiB 传输（162.7 MiB/s）
> 和 kill -9 续传（复用 8 chunks）验证，认证/远端代理/异常/独立性能基准
> 待执行。常驻 server 实现完成（2026-12-15）：`qsync server
> --control-socket/--start/--stop` 与 `qsync send --server-socket`，Unix
> socket 控制入口、无新增鉴权、串行会话，控制协议 v3 不变；TCP 已通过 fake
> SSH e2e 和真实 OpenSSH 跨机 10 GiB 连续传输/busy/kill -9/stop 续传验证；
> QUIC/`both` 扩展支持 `--transport quic|both`、每会话独立 QUIC endpoint
> 和 `--protocol quic|auto`，fake SSH e2e 通过（端口复用、both 切换、
> `--start` 参数转发）和真实 OpenSSH 跨机 10 GiB QUIC 验证（连续传输、
> busy、kill -9 sender/server、stop/restart 续传，约 212–230 MiB/s，
> SHA-256 一致）；每会话 QUIC endpoint 创建约 0.8 ms（N=1）到 3.5–6.0 ms
> （N=16）。设计见 `docs/persistent-server.md`。
> 高带宽测试 10GE 阶段完成（2026-12-16）：使用 v0.3.0 发布二进制和
> 10 GiB 非周期随机 tmpfs 数据（一次性 `server --stdio`，非常驻 server）；
> 10GE LAN TCP+BBR/`auto` 正向 1121.1/1121.3、反向 1115.1/1114.9
> MiB/s，QUIC N=1 216.5/229.0 MiB/s；10G WAN 正向 6 条件 TCP
> 203.4/188.2/128.4/97.4/86.0/56.6、QUIC N=1
> 169.0/141.6/110.1/97.7/80.0/62.9 MiB/s，`auto` 在新内核发送端全选
> TCP；全部正式测量 SHA-256 通过、UDP 错误 0。WAN 反向/老内核 CUBIC、
> 10GE 扩展扫描后由 v0.9.0 混合内核补全矩阵覆盖（2026-12-25/26，158
> measured + 50 warmup 全部通过；LAN 扫描、WAN 反向 quic/auto 与老内核
> CUBIC 慢速点）；10GE v0.9.0 收尾验证（常驻 server 最小回归、SSH/SOCKS5、
> iptables 端口段）于 2026-12-26 完成（报告 §11）；200GE 待执行；50GE LAN
> 已于 2026-12-18 完成，见
> [50GE 报告](../experiments/reports/m9-hb-50ge.md)。详见
> [10GE 报告](../experiments/reports/m9-hb-10ge.md) §10–§11。
> 常驻 server 与一次性 server 的 10GE 对照完成（2026-12-16）：HEAD
> `9de8845` 常驻端完成 LAN 双向 + WAN 正向 6 条件，72/72 正式测量通过；
> 24 组中位数变化中位数 -0.06%（范围 -5.56% 到 +1.48%），无系统性吞吐
> 差异；完整队列约 3 小时 02 分，与一次性两阶段活动耗时几乎相同。
> 详见 [常驻 server 对照报告](../experiments/reports/m9-hb-10ge-persistent.md)。
> 高带宽测试 50GE 阶段完成（2026-12-18）：HEAD `5cd8678` 静态 musl、
> 32 GiB tmpfs、常驻单 server `--transport both` 串行复用，39/39 正式
> 测量通过；LAN 正向 TCP/`auto` 中位数 3678.5/3213.7 MiB/s，反向 TCP
> 2182.6；QUIC N=1 494.1，N=8 多连接 2098.8 MiB/s。正向受 LACP slave
> 偏斜（最忙 20.3–24.2 Gbps）、单连接约 1 GiB/s 和接收端扩展限制，未达
> 50GE 线速；接收端诊断与 netem v3（2026-12-21）在源端口均衡流 +
> UDP GRO 下取得无 netem 47.0Gbps（约 48.4Gbps wire）、0–0.002% 丢包
> 基线；txdiag（2026-12-21）将发送侧突发丢包定位为 A bond slave 叶子
> `fq_codel` 的 CoDel AQM（bigfq 无效，aqmoff/pfifo 叶子可消除），
> 剩余为 netem 0.01% GSO 46 分段粒度丢包和 B `rx_discards_phy`
> （0.014–0.019%，baseline 0.037–0.076%），50GE WAN 正式矩阵暂不
> 启动。2026-12-22 完成 50GE LAN profiling、tmpfs mmap 写路径实验、
> 磁盘/tmpfs 与 checkpoint 对照、本地存储评估和传输层 bond 自适应
> 流均衡（`layer3+4`/未知策略按源端口探测，`layer2+3`/`layer2` 回退；
> 均衡后 slave 约 50/50，FWD-P16 中位 5234.2 MiB/s，REV-P8 +26.4%）；
> mmap 写路径因只对 tmpfs 有收益且普通磁盘回退，随后已移除并恢复
> `pwrite`。当前节点存储写仅约 0.4–0.6 GB/s，50GE 存储到存储后续需
> 本地 NVMe。截至 2026-12-22，50GE 完整实验矩阵尚未完成：仅完成
> 32 GiB LAN 基线 39/39 和优化后 TCP 流均衡子集（21+21 measured）；
> 优化后完整 LAN 复测、50GE WAN 正式矩阵（2026-12-24 已完成 6 条件
> 仿真基线，见 50GE 报告 §7.10；qsync 1 GiB/32 GiB 烟测通过，正式矩阵
> 已启动并按计划中止，保留 20 行 measured partial raw，转入单轮优化
> 探索；round 1/2 确认 TCP socket buffer 上限并实现可选
> `--tcp-socket-buffer`（默认未启用），6 条件 8 GiB 小覆盖中 P16+BUF32
> 100/200ms 0.01% 达 2086.8/1200.4 MiB/s，见 §7.11–§7.14；QUIC 32 GiB
> 稳态 round 5 中 N4/N8 为 988.2/1110.0 MiB/s，N8 相对 N4 仅 +12.3%、
> 扩展次线性，见 §7.15；round 6 `--inflight-chunks 2` 使 N8 升至
> 1346.9 MiB/s（+21.3%）、N4 977.6 持平，但 N8 接收端 CPU 约 7 核、
> RSS 约 410 MiB，见 §7.16）和 NVMe 存储到
> 存储测试均未执行；面向
> 具体环境的 50GE/LAG/NVMe/多 server 并发专项暂不启动（见 §10.5）。
> 2026-12-23 完成 C1 单写者/写合并原型 50GE tmpfs A/B（回退
> 38.7%–46.7%）和 C2 同 inode 对齐 `O_DIRECT` 原型验证：NVMe/XFS A/B
> 提升 276.7%–291.5%，NVMe/ext4 提升 174.1%–198.1%，P1 不变，
> XFS/ext4 `kill -9` 续传/SHA 通过，50GE tmpfs 自动回退 C0 且与
> buffered 无可见退化（报告 §7.9）；2026-12-25 C2 已产品化为显式
> `--write-mode buffered|direct`（默认仍 buffered），C1 原型与
> `QSYNC_WRITE_MODE` 环境变量已移除，C3 不启动；8 GiB 产品路径验证通过
> （XFS direct 相对 buffered +229.7%–248.1%、ext4 +179.1%–206.4%，
> tmpfs 回退且 -0.0%），见报告 §7.19。2026-12-25 50GE 最小回归与
> commit 流水线 NVMe 真实磁盘 A/B 完成：5/5 measured 通过（WAN TCP
> 2669.7、QUIC 1363.4 MiB/s，tmpfs direct 回退日志验证通过）；
> commit 流水线 buffered XFS 1944.3 vs 1436.7（+35.3%）、ext4 1191.1
> vs 1058.0（+12.6%），direct 无显著差异（0.0%/+0.7%），保留流水线，
> 见报告 §7.20。
> 详见 [50GE 报告](../experiments/reports/m9-hb-50ge.md)。
> v0.9.0 之后、当前 `main` 分支已完成但尚未发布：checkpoint/meta v2
> （2027-01-02）、`--bw-limit`（2027-01-01）、`qsync receive` SSH 拉取与
> 直连/QUIC/多承载阶段 1/2（2027-01-02）、`qsync send` 多 SSH 隧道
> （2027-01-02）；详见 §7 决策记录。
> 本文记录当前基线、部署边界、主要缺口、M6 计划和功能取舍。用户操作见
> [用户指南](user-guide.md)，协议细节见
> [v0.1 实现规格](v0.1-implementation-spec.md)。

## 1. 当前基线

qsync 已经完成从单文件传输到真实网络验证的闭环：

- **M1～M3**：多 TCP 连接、56 B 帧、BLAKE3、chunk 哈希、`.part`/`.meta`、
  bitmap、checkpoint 和 kill -9 续传。
- **M4**：SSH 控制面、JSON Lines 控制协议、真实 `qsync` 二进制和独立 TCP
  数据面。
- **M5**：真实 sshd 容器基线、物理 10GE 服务器、真实 SSH kill -9 续传、
  容器 NAT/防火墙、ACK 丢失和最终 rename 崩溃残局测试。
- **验证结果**：容器 tmpfs 约 2.17 GiB/s；10 GiB 磁盘约 740 MiB/s；物理
  10GE 的 tmpfs 目标约 1119 MiB/s（接近 iperf3 线速），`/data` 约
  750 MiB/s（磁盘瓶颈）。
- **工程底座**：workspace 的 fmt/clippy/test 通过；`.github/workflows/ci.yml`
  已覆盖 fmt/clippy/test、原型检查和 host release build。

结论：核心传输链路、续传语义、真实网络路径和发布闭环已经具备。WAN 高延时/
丢包场景需要发送端内核 BBR：1 Gbps、100 ms RTT、0.1% 丢包、10 GiB 实测
BBR 105.6 MiB/s（链路上限的 93%），CUBIC 只有 7.4 MiB/s。

## 2. 部署形态：容器优先

qsync 的主要运行形式是**容器内的 qsync 进程**，不是宿主机上的外部命令。
宿主机二进制仍然保留，作为调试和兜底方式。

### 2.1 角色划分

- **sender 容器**：包含 `qsync` 和 OpenSSH client；挂载源文件；执行
  `qsync send`。
- **receiver**：节点自身的 sshd，或计算框架的 node-agent 容器内置 sshd；
  需要可执行的 `qsync`，以及可写的目标目录和放行的数据端口段。
- **node-agent**：属于计算框架，不属于 qsync。qsync 不实现 node-agent、
  不设计它的 API，也不要求它理解 qsync 控制消息。
- qsync 对 receiver 的唯一契约是：SSH 端点能执行
  `qsync server --stdio`，并且数据端口段从 sender 可达。

### 2.2 控制面与数据面

保持现有分层：

- **控制面**：SSH stdio 上的 JSON Lines，负责 `ready`、`file_info`、
  `config`、`finish`、`result`。
- **数据面**：独立 TCP 连接，负责帧、BLAKE3、ACK 和 checkpoint；默认直连
  qsync server，仅 SSH 可达时可由 `--data-path ssh` 或 `auto` 回退经同一
  SSH 路径的 `-L` 转发；需要统一代理出口时可由 `--data-path socks5` 经
  外部 SOCKS5 TCP 代理转发（可选用户名/密码认证）。

node-agent 可以提供 SSH 入口和容器生命周期，但**不应自定义代理数据面**。
默认数据连接直连 qsync server，避免额外转发、状态和吞吐损失；
`--data-path ssh` 使用 OpenSSH/sshd TCP 端口转发作为可达性兜底，
`--data-path socks5` 仅使用外部代理的 SOCKS5 TCP `CONNECT`。

### 2.3 qsync server 生命周期

qsync 的边界是明确的：

```text
qsync send
  -> ssh <target> "qsync server --stdio"
  -> ready/config
  -> 独立 TCP 数据连接
  -> finish/result
  -> server 退出
```

- `qsync send` 自己通过 SSH 启动远端 `qsync server --stdio`；server 只服务
  本次传输，完成后退出。server 启动是 qsync 自身的显式步骤，不交给 node-agent
  代管；编排脚本只负责 receiver/SSH 端点，不单独启动 qsync server。
- **多次 `qsync send` = 多次 SSH 会话 = 多个一次性 server 进程**。不同目标
  可以并发；同一目标会争用 `.qsync.part`/`.qsync.meta`，应串行或改用不同
  目标路径。
- 默认仍是一次性 server；2026-12-15 起新增可选的常驻 server：
  `qsync server --control-socket`/`--start`/`--stop` 通过权限 0600 的本机
  Unix socket 控制，`qsync send --server-socket` 经 SSH `server --attach`
  串行复用同一进程，不新增控制面鉴权、不改变控制协议；支持
  `--transport tcp|quic|both`，每个会话独立创建并释放数据面 endpoint，
  见 [persistent-server.md](persistent-server.md)。并发会话和排队不在当前
  范围内。
- v0.1 **不实现 `qsync receive`**。node-agent 内置 sshd 已经覆盖“节点没有
  宿主 sshd”的场景；只有完全不允许 SSH 时，才需要独立的直连接收模式。

### 2.4 如果未来需要无 SSH 接收

只有在“接收端不能运行 sshd、不能配置 SSH key”成为硬约束时，才评估最小
`qsync receive`：

- 一次性监听，`--once` 后退出，不做守护进程；
- 控制面走独立 TCP JSON Lines，数据面仍走独立 TCP；
- 复用现有 `Receiver` 和控制消息；
- 新增控制面 token，不能只依赖数据面 AUTH；
- 不引入服务发现、自动重连、加密或目录传输。

这是 v0.2 的候选，不是 v0.1.1 的发布阻断项。

2026-12-30 另完成并实现 SSH pull 型 `qsync receive`，用于“只有接收端能
发起 SSH、源端无法连回接收端”的受限网络场景：接收端主动 SSH 到源端运行
隐藏 `qsync sender --stdio`，控制沿用 SSH stdio 和控制协议 v3，数据仍走独立
TCP 并经同一 SSH 的 `-R` 反向转发；不新增无 SSH 控制面、鉴权或协议版本。
它与本节的无 SSH 独立接收是两条不同需求，不合并实施。fake SSH e2e 和真实
OpenSSH 容器验证通过（128 MiB SHA、512 MiB kill -9 续传、`AllowTcpForwarding=no`
错误路径）；跨机真实网络和 1 GiB 以上吞吐基准待验证。详见
[ssh-data-channel.md](ssh-data-channel.md) §9。

## 3. 主要缺口

### P0：发布阻断项（已解决 2026-12-12）

1. **版本化发布产物**：`scripts/build-release.sh` 产出静态 musl tarball 和
   `SHA256SUMS`；release workflow 上传 GitHub Release。
2. **Docker 默认 target**：`runtime` 已移到 Dockerfile 最后，plain
   `docker build .` 得到生产镜像。
3. **CI release job**：`.github/workflows/release.yml` 在 `v*` tag 上构建、
   校验静态链接并上传产物。
4. **安装/运维文档**：README 和用户指南已补 tarball 安装、校验和、SSH、
   端口段和故障排查；release notes 已入库。
5. **版本与发布流程**：工具链固定 `1.100.1`，所有发布构建使用 `--locked`；
   新增 `CHANGELOG.md`。
6. **产物级烟测**：已用最终静态二进制完成真实跨机 1 GiB 传输和 kill -9 续传，
   目标 SHA-256 一致、无 sidecar 残留。

### P1：v0.1 规格偏差或可运维性问题

1. **进度输出过于简单**（已解决 2026-12-12）：v0.1.1 增加百分比/速率/ETA
   进度行；TTY 原地刷新，非 TTY 降频输出。
2. **WAN 部署前提**：高延时/丢包链路要求发送端内核 >= 4.9 并启用 BBR；
   用户指南和 M7 报告已写明，部署时需要确认。CentOS 7（3.10）不满足。
   M9 设计中的 QUIC 数据面面向该场景；实现前默认仍按 TCP+BBR 部署。
3. **SSH 可达但数据端口不可达**（已解决 2026-12-15）：新增
   `--data-path auto|direct|ssh`；`auto` 在零条直连数据连接成功时回退到
   独立 `ssh -N -L` TCP 隧道，`ssh` 强制隧道，`direct` 保持严格直连。
   设计见 [ssh-data-channel.md](ssh-data-channel.md)。
4. **统一代理出口**（已解决 2026-12-15）：新增 `--data-path socks5` 和
   `--socks5`（可选 `--socks5-user`/`--socks5-password`），通过外部 SOCKS5
   代理的 TCP `CONNECT` 传输数据；强制 TCP、不探测/回退 QUIC，控制协议和
   server 不变。设计见 [socks5-data-path.md](socks5-data-path.md)。
5. **常驻 server / 多次传输复用**（已解决 2026-12-15，TCP/QUIC 串行）：
   `--control-socket`/`--start`/`--stop` 与 `qsync send --server-socket`，
   控制入口为权限 0600 的本机 Unix socket，不新增鉴权；支持
   `--transport tcp|quic|both`，每会话独立创建数据面 endpoint；会话串行、
   busy 立即报错，`--stop` 取消活动会话并保留续传状态。设计见
   [persistent-server.md](persistent-server.md)。

### 不属于缺口的明确边界

TLS/QUIC、自动重连、NAT 穿透、目录/多文件、压缩/去重/增量、守护进程/Web UI/
配置文件、Windows/macOS、全文件强制校验都不在 v0.1 范围内。它们需要新的威胁
模型、manifest 层或长期服务模型，不能用“顺手加”的方式进入 M6。

## 4. M6 计划：最小发布闭环

### M6-1 冻结发布范围（已完成 2026-12-12）

- 支持平台：Linux x86_64、静态 musl、外部 OpenSSH；用 CentOS 7 和 Debian 13
  作为代表环境。
- 明确数据面 IPv4-only；IPv6 目标写法仅解析，不建立数据连接。
- 明确安全边界：可信局域网、明文 TCP；不可信网络必须由 VPN 或受控隧道承载。
- 明确 v0.1 不做项，写入 release notes。
- 发布产物只做静态 tarball + `SHA256SUMS`；不发布 registry 镜像。

### M6-2 可复现构建与产物（已完成 2026-12-12）

- 固定发布工具链，所有 cargo 命令加 `--locked`。
- 构建 `x86_64-unknown-linux-musl` 静态二进制。
- 产出带版本号的 tarball，包含二进制、`LICENSE-MIT`、README/安装说明；
  生成 `SHA256SUMS`。
- CI 增加 release job；tag 时构建并上传 GitHub Release。
- 容器优先场景下，发布 `qsync` 自身镜像；receiver 的 sshd 由宿主或计算框架
  的 node-agent 提供，qsync 仓库不构建 node-agent 镜像。
- 先不做 deb/rpm/多架构矩阵，除非出现明确分发需求。
- 已固定工具链 `1.100.1` 和 `--locked`；`scripts/build-release.sh` 产出
  tarball/`SHA256SUMS`；`release.yml` 在 `v*` tag 上构建并上传。

### M6-3 用户文档（已完成 2026-12-12）

- `docs/user-guide.md`：容器优先的安装、运行、续传、防火墙/NAT、退出码、
  安全边界和故障排查。
- `README.md`：只保留最短入口和链接。
- release notes/CHANGELOG：版本、产物、校验和、已知限制。
- 已新增 `CHANGELOG.md`、`docs/release-notes-v0.1.0.md`，用户指南和 README
  补充 tarball 安装步骤。

### M6-4 发布验证（已完成 2026-12-12）

1. `cargo fmt --all -- --check`、clippy、workspace 测试。
2. 构建最终静态 tarball，校验 SHA-256。
3. 在干净 Debian 13 和 CentOS 7（或 glibc 2.17 环境）各跑一次 1 GiB 真实
   SSH 传输。
4. 校验目标 SHA-256、无 `.part`/`.meta` 残留；再跑一次中断续传。
5. 按用户文档从零执行一遍，确认命令可用。
6. 记录 release notes、已知限制和验证结果。

`v0.1.0` tag 已触发 CI release：test 和 release job 均通过，GitHub Release
生成 tarball 和 `SHA256SUMS`。下载产物校验 SHA-256 后，在真实跨机环境完成
1 GiB 传输：目标 SHA-256 一致、无 sidecar 残留；kill -9 续传跳过已提交
chunk。Debian 13 环境验证了静态二进制可执行。

### M6-5 可选小修，不阻塞发布

v0.1.1 已完成最小进度行和 IPv4/IPv6 双栈监听；空模块已清理。

v0.1.1 已于 2026-12-12 发布：tag 触发 CI release，产物为静态 musl tarball +
`SHA256SUMS`。CI 产物校验通过；另用发布 tarball 在容器内复测 IPv4/IPv6
loopback 各 1 GiB：目标 SHA-256 一致、无 sidecar 残留，TTY 进度行原地刷新并在
结束时清行。跨机 IPv6、目标防火墙和安全组场景仍未实测。

## 5. CLI 参数配置

### 5.1 用户可配置参数

| 参数 | 作用 | 默认/范围 | 生效侧 |
|---|---|---|---|
| `--parallel N` | 并行连接数；QUIC 下为 stream 数 | 8，1～32 | client → server |
| `--chunk-size SIZE` | chunk 大小 | TCP 16 MiB / QUIC 8 MiB，4～64 MiB，1 MiB 对齐 | client → server |
| `--memory-limit auto\|SIZE` | 内存预算上限 | auto；`min(MemAvailable×20%, 1 GiB)` | client |
| `--checkpoint-bytes SIZE` | checkpoint 字节阈值 | 16 MiB，> 0 | server |
| `--checkpoint-interval DURATION` | checkpoint 时间间隔 | 100 ms，> 0 | server |
| `--inflight-chunks N` | 每 worker 未 commit chunk 上限 | TCP 2 / QUIC 1，1～8 | client |
| `--connect-timeout DURATION` | TCP connect / 隧道本地连接 / SOCKS5 建连与握手 / QUIC 握手超时 | 10 s，> 0 | client |
| `--idle-timeout DURATION` | 接收端无有效帧多久后退出 | 60 s，> 0 | server |
| `--bw-limit SIZE` | 发送端聚合数据速率上限（字节/秒，如 `100m`/`500k`）；覆盖 TCP/QUIC 及所有数据路径；`receive` 转发给远端 sender；不写入 `.meta` | 未设置，> 0 | client（发送端） |
| `--port-range A-B` | 数据端口范围（TCP/UDP） | 临时端口 | server |
| `--tcp-socket-buffer SIZE` | 每 TCP 数据 socket 的 `SO_SNDBUF`/`SO_RCVBUF` 请求；未设置由 OS 自动调优，受 `net.core.rmem_max`/`wmem_max` 限制 | 未设置，> 0 | client + server |
| `--write-mode buffered\|direct` | 接收端写路径；`direct` 尝试对齐 `O_DIRECT`，不支持的 FS/非对齐尾块/单 worker 回退 buffered；一次性 server 由 send 透传，常驻 server 启动时固定 | buffered | server |
| `--ssh PATH` | SSH 可执行文件 | `ssh` | client |
| `--remote-bin PATH` | 远端 qsync 路径 | `qsync` | client |
| `--overwrite` | 覆盖目标/重建残留状态 | false | server |
| `--encrypt off` | v0.1 仅 off | off | client |
| `--protocol auto\|tcp\|quic` | 数据面传输；`auto` 按本机 BBR 和 QUIC 探测选择 | auto | client |
| `--data-path auto\|direct\|ssh\|socks5` | 数据通道路径；`auto` 直连优先、零连接成功才回退 SSH TCP 隧道；`ssh` 强制 SSH 隧道；`socks5` 强制外部 SOCKS5 TCP 代理；`ssh`/`socks5` 只支持 TCP | auto | client |
| `--ssh-carriers auto\|1\|2\|3` | SSH 数据承载/隧道数：`auto` 取 `min(3, parallel)`；显式 N 须 `N <= parallel`；send 用于 `--data-path ssh` 和 `auto` 回退（独立 `ssh -N -L`，流按 `i % N` 轮询）；receive 用于反向 `ssh -N -R` 多承载；direct/socks5 不建隧道 | auto | client（send/receive） |
| `--socks5 HOST:PORT` | 外部 SOCKS5 代理地址；仅配合 `--data-path socks5` | 无 | client |
| `--socks5-user USER` / `--socks5-password PASSWORD` | 可选 RFC 1929 认证；必须成对，长度 1～255 字节 | 无 | client |
| `--server-socket PATH` | 远端常驻 server 的 Unix socket；支持 `--protocol tcp|quic|auto`，非默认 server 侧参数（含 `--quic-connections`、`--write-mode direct`）不能传入 | 无 | client |
| `--verbose` | 详细日志 | false | 双端 |

约定：

- `DURATION` 支持 `500ms`、`2s`、`1m`、`1h`；`SIZE` 复用现有 `parse_size`。
- server 侧参数由 `qsync send` 通过 `remote_command` 传给远端
  `qsync server --stdio`；控制协议 v2 的 `file_info.transport` 见
  [quic-data-plane.md](quic-data-plane.md)。
- `--inflight-chunks` 只影响发送端 ACK 窗口，不改变接收端单连接状态机；上限
  保持 8，避免放大失败重传窗口。
- `--checkpoint-bytes` 和 `--checkpoint-interval` 只影响提交频率，不改变
  “数据同步 → meta 持久化 → ACK”的顺序。
- `qsync server` 也接受 checkpoint/idle 参数，便于手工调试；正常使用由
  `qsync send` 传入。
- `--data-path ssh` 与 `--protocol quic` 组合是参数错误；`auto` 选择 QUIC
  后不回退隧道；隧道只使用 TCP，控制协议、帧格式和恢复语义不变。
- `--data-path socks5` 要求 `--socks5`；与 `--protocol quic` 组合是参数
  错误；`--socks5*` 参数只能与 `--data-path socks5` 一起使用；该路径强制
  TCP、不探测 QUIC、不回退 SSH 隧道。
- `qsync server --control-socket PATH` 为前台常驻 server，支持
  `--transport tcp|quic|both`（默认 tcp）；`--start`/`--stop` 通过控制信道
  启停，`--attach` 是内部中继；`qsync send --server-socket PATH` 复用该
  server，串行会话，`--protocol` 和 `--quic-udp-buffer` 按会话生效，其余
  server 侧参数由常驻进程启动时固定。
- `--tcp-socket-buffer` 仅在显式指定时设置 TCP 数据 socket 的
  `SO_SNDBUF`/`SO_RCVBUF`；发送端由 `send` 设置，一次性 server 通过
  `remote_command` 透传并在发送 `ready` 前设置 TCP listener（accepted
  socket 继承）；常驻 server 接收侧由启动参数固定，`send --server-socket
  --tcp-socket-buffer` 仅设置发送侧。内核可能翻倍/截断；qsync 记录实际
  生效值并在截断或失败时告警，不修改 sysctl；未设置时保持 OS 自动调优。
- `--write-mode` 默认 `buffered`；`direct` 仅在 `parallel > 1`、多 chunk
  的传输中尝试对 `.part` 对齐 `O_DIRECT` 写，每 worker 增加 1 MiB 对齐
  缓冲并计入 `--memory-limit` 检查；不支持的 FS/非对齐尾块/单 worker 或
  运行时 `EINVAL`/`EOPNOTSUPP`/`ENOSYS` 自动回退/降级 buffered，接收端
  日志和 `--verbose` 记录实际模式，回退告警。一次性 server 由 `send
  --write-mode direct` 透传（默认不写该参数以兼容旧远端）；常驻 server
  在启动时固定，`send --server-socket` 传非默认值报配置错误（退出码 2）。
- `--bw-limit` 在发送端数据面用跨连接/stream 共享的节拍器限速，只计
  CHUNK_DATA payload，帧粒度 1 MiB；`qsync send`/`receive` 接受并由
  `receive` 透传给远端 sender，`qsync server` 不接受，`send --server-socket`
  作为发送端本地会话参数生效。`--bw-limit` 不写入 `.meta`，重跑时可修改。
  低速时需注意 `--idle-timeout`（接收端帧空闲检测和 QUIC 连接
  `max_idle_timeout` 共用；默认 60 s 对应约 17.1 KiB/s，接近/低于时需调大；
  `--server-socket` 需在 server 启动时调大）。详见
  [bandwidth-limit.md](bandwidth-limit.md)。

### 5.2 内存预算

`--memory-limit` 是**上限/预算**，不是缓存大小；qsync 不根据预算动态扩缩
buffer，也不做运行时调参。实际内存主要由 `--parallel` 决定。

```text
auto:   min(MemAvailable * 20%, 1 GiB)
显式值: min(用户值, MemAvailable * 20%, 1 GiB)
required = parallel × (1 MiB 帧缓冲 + 64 KiB 读缓冲) + 8 MiB 固定开销 + QUIC extra
QUIC extra = 64 MiB + parallel × 8 MiB（显式 quic 或 auto 的 both 模式）
required > budget => 退出码 2
```

`/proc/meminfo` 不可读或缺少 `MemAvailable` 时按内部错误退出（10）。
`--tcp-socket-buffer` 是显式内核 socket 缓冲请求，不按 `--memory-limit`
动态计算，也不计入上述进程预算；默认未设置，启用后每连接缓冲内存随该值和
`--parallel` 增长，选择时应考虑可用内存。

### 5.3 保持内部常量

- 帧缓冲 1 MiB：协议帧上限，不做参数；
- `--parallel` 上限 32：防止误配置和无依据调参；
- chunk 4～64 MiB：协议和内存边界；
- `ready`/`config`/`result` 内部超时；
- 进度刷新间隔 1 秒；
- 接收端等待数据连接的 accept timeout 60 秒。

这些是协议约束或安全边界，不适合暴露成用户参数。

### 5.4 实施记录

2026-12-12 已完成：

1. `crates/qsync/src/cli.rs`：新增参数、`DURATION` 解析和范围校验。
2. `client.rs`/`server.rs`/`ssh.rs`：两端接线；server 参数通过远端命令传递。
3. `qsync-core/src/resource.rs`：实现 `MemAvailable × 20%` / 1 GiB 预算检查。
4. 测试：参数解析、范围校验、远端命令转义和预算拒绝路径。
5. 用户指南、规格和帮助文本同步。

## 6. 功能取舍

| 功能 | 建议 | 理由 |
|---|---|---|
| 进度行（百分比/速率/ETA） | v0.1.1 已完成 | 10 GiB 场景可用性提升，成本低 |
| IPv6 数据面 | v0.1.1 已完成双栈监听 | 同一端口接受 IPv4/IPv6；跨机路径待实测 |
| `--verify` 全文件校验 | 暂缓 | 需要重读 10 GiB；现有帧/chunk 校验不覆盖落盘后位腐 |
| SSH 隧道/SOCKS5 TCP 代理/`--data-host`/NAT 穿透 | SSH TCP 转发和 SOCKS5 TCP 代理已完成（2026-12-15）；SSH 方案评审完成（2026-12-22，独立 `ssh -N -L` 主方案，不复用控制 SSH stdio）；SSH 真实 OpenSSH 容器和跨机 10GE 验证完成（显式隧道、`auto` 回退、SSH config 别名、`ProxyJump`、`AllowTcpForwarding` 禁用、1 GiB kill -9 续传、10 GiB 传输）；2026-12-26 10GE 收尾在接收端用 iptables 完成端口段阻断/`auto` 回退/放行验证，并用本机 OpenSSH `ssh -N -D` 真实 SOCKS5 代理完成 1 GiB 传输和 kill -9 续传（主机 iptables，硬件防火墙/云安全组未验证；SOCKS5 认证/远端/异常/独立性能基准待执行）；2027-01-02 实现 `qsync send` 固定最多 3 条独立 `ssh -N -L` 多隧道（`--ssh-carriers auto\|1\|2\|3`，默认 `auto = min(3, parallel)`，按 `i % N` 轮询数据流，额外隧道失败降级，见 [ssh-data-channel.md](ssh-data-channel.md) §10）；`--data-host`/NAT 穿透仍暂缓 | 仅 SSH 可达时使用 `--data-path ssh` 或 `auto` 回退；独立隧道复用现有 sshd 端口、不新增 SSH 服务端端口、禁用压缩、Linux `PR_SET_PDEATHSIG` 防遗留；作为可达性保底支持固定最多 3 条隧道（`--ssh-carriers 1` 保持单隧道），不做运行时增删；统一代理出口使用 `--data-path socks5`（仅 TCP `CONNECT`，不加密、不支持 UDP）；不实现 UDP 隧道、NAT 打洞或 stdio 复用 |
| 自动重连 | 不做 | 重跑续传已满足需求，自动重连会增加状态机 |
| TLS/加密 | v0.2 | 威胁模型变化；WAN 先用 WireGuard/SSH 隧道 |
| QUIC 数据面 | M9 已立项，Q0 通过、Q1/Q2/Q3 完成（见 §9） | M8：老内核发送端 100 ms/0.1% 丢包 10 GiB，QUIC+BBR 65.5 MiB/s vs TCP+CUBIC 8.0（8.2×）；新内核 TCP+BBR 105.0 vs QUIC 65.8；LAN 10GE TCP 1094 vs QUIC 202。M9 Q0（quinn）：老内核 106.3 vs 7.5（14.18×）；新内核 10 GiB 87.5 vs 105.9（82.6%，1 GiB 86.2%），未达 Q-G2 但非阻塞。M9 仅作为无内核 BBR 的 WAN 条件化路径，新内核和 LAN 继续 TCP+BBR |
| 目录/多文件/增量/压缩/去重 | 不做 | 需要 manifest 层，超出单文件目标 |
| 常驻 server（多次传输） | TCP/QUIC/both 串行已实现并通过真实 OpenSSH 10 GiB 验证（2026-12-15） | `--control-socket`/`--start`/`--stop` + `send --server-socket`，权限 0600 本机 Unix socket、无新增鉴权；每会话独立 QUIC endpoint，不跨会话复用；不做并发/排队或服务管理器 |
| 守护进程/Web UI/配置文件 | 不做 | 与一次性/最小常驻模型冲突；常驻仅提供控制 socket 能力 |
| deb/rpm/Homebrew | 条件做 | 先静态 tarball；有明确分发需求再做 |
| `--json`/`--quiet` | 条件做 | 自动化场景需要时再加 |
| 速率限制/多源/拉取模式 | 速率限制/多源不做；拉取模式（SSH pull `qsync receive`）已实现（2026-12-30），阶段 1 数据通路扩展（2027-01-02）和阶段 2 固定反向 SSH 多承载（2027-01-02）完成 | 默认 `--data-path ssh` 为反向 SSH TCP 保底（默认 `auto = min(3, parallel)` 条独立承载，上限 3，`--ssh-carriers 1` 保持单隧道）；新增 `--data-path direct|auto` 直连 TCP/QUIC 并复用 send 连接栈，设计/验证见 [ssh-data-channel.md](ssh-data-channel.md) §9–§9.11 和 [receive-data-path-optimization.md](receive-data-path-optimization.md)；不做运行时增益扩容；仍不支持 SOCKS5/自动重连/常驻 receive |
| Prometheus/指标 | 不做 | 没有守护进程，采集模型不匹配 |

## 7. 决策记录

- **2026-12-11**：qsync 主要运行形式为容器内进程；node-agent 属于计算框架，
  qsync 不实现 node-agent。
- **2026-12-11**：保持控制面/数据面分离；node-agent 不代理数据面。
- **2026-12-11**：`qsync send` 通过 SSH 启动一次性 `qsync server --stdio`；
  多次 send 使用多个 server 进程，不做常驻多传输 server。
- **2026-12-11**：v0.1 不实现 `qsync receive`；无 SSH 场景留到后续评估。
- **2026-12-11**：M6 先完成发布闭环，功能类缺口按 v0.1.1 小修处理。
- **2026-12-12**：CLI 参数配置落地：checkpoint、in-flight、连接/idle 超时
  可通过 `qsync send` 配置；server 侧参数由远端命令传入；`--memory-limit`
  执行真实预算检查。
- **2026-12-12**：v0.1 数据面明确 IPv4-only；IPv6 目标仅解析，不建立数据
  连接，双栈监听留 v0.1.1。
- **2026-12-12**：v0.1.1 完成最小进度行和 IPv4/IPv6 双栈监听；双栈使用
  `IPV6_V6ONLY=0` 的 `[::]` socket，IPv6 不可用时回退 `0.0.0.0`。
- **2026-12-12**：v0.1.0 发布产物为静态 musl tarball + `SHA256SUMS`；不发布
  registry 镜像。
- **2026-12-12**：v0.1.1 发布进度行和 IPv4/IPv6 双栈监听；控制协议版本不变，
  产物仍为静态 musl tarball + `SHA256SUMS`。
- **2026-12-12**：WAN 高延时/丢包场景要求发送端内核 >= 4.9 并启用 BBR；
  10 GiB、100 ms、0.1% 丢包实测 BBR 105.6 MiB/s（1 Gbps 上限的 93%），
  CUBIC 7.4 MiB/s。见 `experiments/reports/m7-wan.md`。
- **2026-12-12**：v0.1.x 不引入 QUIC；TCP+BBR 已接近链路上限，QUIC 的
  BBR 上限相同且重写成本高。触发条件：无法启用 BBR、必须内置加密且不能用
  隧道、或需要 UDP 打洞。
- **2026-12-12**：目标部署平台明确为 Rocky Linux 9+（内核 5.14+/6.x）；
  CentOS 7 仅作历史验证环境，无 BBR。
- **2026-12-12**：WAN 场景将 QUIC 纳入评估（修订同日“v0.1.x 不引入 QUIC”
  的结论）。广域网丢包概率更高，拥塞控制是吞吐的决定性因素；发送端内核较老、
  无法启用 BBR 时，用户态 QUIC 实现可自带 BBR 等新拥塞控制，绕开旧内核的
  限制。LAN 低丢包场景仍以 TCP 多流为主（已接近线速，QUIC 用户态开销更高）；
  是否实现取决于目标 WAN 的实测收益，v0.1 不做。
- **2026-12-12**：M8 QUIC 评估完成（判定门槛见 §8）。G1 成立：老内核发送端
  100 ms/0.1% 丢包、10 GiB，QUIC+BBR 65.5 MiB/s vs TCP+CUBIC 8.0（8.2×）；
  G2、G3 不成立：新内核 100 ms/0.1% 下 QUIC 65.8 vs TCP+BBR 105.0，LAN
  10GE 下 QUIC 202 vs TCP 1094。结论：v0.1.x 不实现 QUIC；目标平台保持
  TCP+BBR；仅当发送端无法启用内核 BBR 且实测 CUBIC 塌陷时，才评估条件化
  QUIC 数据面。见 `experiments/reports/m8-quic.md`。
- **2026-12-12**：老内核 WAN 需求确认客观存在。QUIC 数据面集成从
  “条件化候选”转为单独立项（§9），不随 v0.1.x 发布；目标平台仍以
  TCP+BBR 为主路径。
- **2026-12-12**：M9 QUIC 数据面设计定稿：server 使用
  `--transport tcp|quic|both`，client 使用 `--protocol tcp|quic|auto`；
  `auto` 在启动 server 前探测本机 BBR，可用走 TCP，不可用启动 both 并用
  QUIC 握手 RTT 选择；控制协议升 v2；一条 QUIC 连接 × N 条 stream；
  quinn 0.11（BBRv1）+ rustls/ring + rcgen。设计见
  [quic-data-plane.md](quic-data-plane.md)。
- **2026-12-12**：M9 Q0 栈验证通过。quinn 静态 musl 在 3.10 可运行；
  老内核 10 GiB、100 ms/0.1% 下 106.3 MiB/s vs TCP+CUBIC 7.5
  （14.18×）；新内核 10 GiB 下为 TCP+BBR 的 82.6%（1 GiB 86.2%），
  未达 Q-G2 的 85%，但 Q-G2 非发布阻塞项。发送端 CPU 95%、RSS
  46 MiB。继续 Q1；1 Gbps 附近 CPU 已接近单核，Q-G6/Q4 复核。见
  [Q0 报告](../experiments/reports/m9-q0.md)。
- **2026-12-12**：M9 Q1 数据面抽象完成。`qsync-core` 引入 `DataStream`、
  `send_streams()`、`run_streams()`；sender/receiver worker 泛化为
  `Read + Write`，TCP adapter 保持现有行为；CLI、控制协议不变。现有测试
  全部通过，新增非 TCP 通用传输测试和 TCP 吞吐回归检查。
- **2026-12-13**：M9 Q2 显式 QUIC 完成。控制协议 v2；server
  `--transport tcp|quic|both`；client `--protocol tcp|quic`；quinn 0.11
  数据面、证书 pin、ALPN `qsync/1` 和阻塞适配落地。自动化覆盖
  IPv4/IPv6 loopback、blake3、交叉续传和证书 pin；手工验证 1 GiB
  loopback 与 kill -9 续传。`auto` 留到 Q3。
- **2026-12-13**：M9 Q3 `auto` 策略完成。`--protocol` 默认改为 `auto`；
  本机 BBR 探测成功时启动 `server --transport tcp` 并在数据 socket 设置
  BBR；失败时启动 `both`，在 `file_info` 前完成 QUIC 握手，RTT ≥ 10 ms
  或握手丢包选 QUIC，否则 TCP；超时/UDP 不可达回退 TCP，证书/TLS 错误
  直接失败。自动化覆盖选择规则、证书 mismatch 分类和 loopback 低 RTT
  选 TCP；手工 netem 60 ms 验证 auto 选 QUIC 并在同一连接完成传输，
  UDP 阻断验证 auto 回退 TCP、显式 quic 失败。测试内核无 BBR，auto+BBR
  路径留 Q4 目标环境验证。
- **2026-12-13**：P4 多连接 QUIC 数据面 D1 原型完成（§9 和
  [quic-data-plane.md](quic-data-plane.md) §13，
  [报告](../experiments/reports/m9-multi.md)）。10GE LAN N=8 为
  3.7–3.9×；老内核 1 Gbps N=2–4 保持 link rate、单核 CPU 降到
  33–62%；10G WAN N=8 338.5、N=16 447.7 MiB/s，N=32 447.2 且
  server 22 核，4–6 Gbps 未达；BBRv2 单连接也未更快。D2 优先
  10GE LAN/1 Gbps 老内核，10G WAN 继续 GSO/GRO/卸载和栈效率评估；
  默认 `--quic-connections 1`，`auto` 策略不变。
- **2026-12-14**：D2 产品集成完成。控制协议 v3
  （`ready.quic={ports,cert_hash,connections}`）；`--quic-connections`
  默认 1，`--quic-udp-buffer` 为总预算；`QuicSession`/`QuicShard`
  每连接独立 runtime/endpoint/socket；首版 fail-fast。产品路径
  10GE LAN 新内核接收端 N=8 921.6 MiB/s（10 GiB 1069.6–1079.9），
  老内核 3.10 接收端 500.7（inflight 4 为 568.8）；老内核 1 Gbps
  N=4 103.0、单连接线程约 16%；默认和 `auto` 策略不变。见
  [D2 报告](../experiments/reports/m9-d2.md)。
- **2026-12-14**：D3 发布验证完成，v0.3.0 范围冻结为多连接 QUIC。
  D-G1 通过；D-G2 1 GiB 通过，10 GiB N=4 为 94.9% 边界；10GE LAN
  新内核接收端 10 GiB N=8 为 1076.0 MiB/s，老内核 3.10 接收端
  519–537（inflight 4 588）。v0.3.0 保持默认 `--quic-connections 1`
  和 `auto` 策略，控制协议 v3 不与 v0.2.0 兼容；10G WAN 不作为本版
  产品承诺。见 [D3 报告](../experiments/reports/m9-d3.md)。
- **2026-12-14**：v0.3.0 之后按 §10 执行后续工作：先启动 W1
  （GSO/GRO/10G WAN 栈效率专项）的 profiling；P6 作为 W1 之后的独立
  A/B，不依赖 P5；P5（两级 ACK/批量提交）等 100G 目标明确后再做。
  P2/P3、25GE+ 多连接暂缓；默认 `--quic-connections 1` 和 `auto`
  不变，10G WAN 仍不作为产品承诺。摘要见
  [quic-data-plane.md](quic-data-plane.md) §12.6。
- **2026-12-14**：W1-0（v0.3.0 10G WAN 基线与 profiling）完成。
  10 GiB、10 Gbps netem/100 ms/0.1% 丢包下 QUIC N=1/4/8/16 中位数
  141.2/202.6/195.6/325.3 MiB/s；TCP+BBR（parallel 8，8 连接）188.4；
  N=16 接收端
  锁/Futex 约 38.2%、UDP rcvbuf 错误约 1.06–1.18M，AEAD+BLAKE3
  约 7.6%；GSO 已在发送端生效，接收端 3.10 无 UDP GRO。go/no-go：
  W1-1 优先接收端阻塞适配器/读路径与 UDP 缓冲；暂不产品化 GSO/GRO、
  不改默认、不启动 P6/P5。详见
  [W1-0 报告](../experiments/reports/m9-w1.md)。
- **2026-12-15**：W1-1 完成（§12.6）。10 GiB 10G WAN 下 UDP 缓冲
  256 MiB 消除 rcvbuf 错误但 N=16 仅 362.6 MiB/s；profiling 与计数器
  将接收端锁/Futex 主因定位到 musl malloc/free 锁竞争，阻塞适配器
  `block_on` 和 commit/state 锁次数不足以解释。mimalloc/jemalloc 主
  A/B 将 N=16 提升约 5–7% 至 367–375 MiB/s，未达 W1-2 门槛
  447.7 MiB/s；通用回归中 10G WAN N=8 回退约 8–10%，10GE LAN 正向
  QUIC 提升 41–82%，TCP/1 Gbps WAN 无吞吐收益且 CPU/RSS 上升。
  按 W1-2 停止分配器替换方向，不改产品代码、默认值或 `auto`，
  P6/P5 未启动（W1-1 后 N=1/4/8 仍约 140–204 MiB/s，P6 启动条件
  随后满足；P6 主 A/B 见下一项）。详见
  [W1-1 报告](../experiments/reports/m9-w1-1.md)。
- **2026-12-15**：SSH 数据通道保底采用独立 `ssh -N -L` TCP 端口转发，
  复用控制通道的 SSH 目标/配置，控制协议与控制消息不变。新增
  `--data-path auto|direct|ssh`；`auto` 仅在零条直连 TCP 连接建立成功时
  回退，QUIC 不经 SSH 隧道，`--protocol quic --data-path ssh` 为参数错误。
  设计见 [ssh-data-channel.md](ssh-data-channel.md)。
- **2026-12-15**：新增 `--data-path socks5` + `--socks5`（可选
  `--socks5-user`/`--socks5-password`），通过外部 SOCKS5 代理的 TCP
  `CONNECT` 建立数据连接；强制 TCP、不探测 QUIC、不自动回退；SOCKS5
  不加密且性能受代理和其出口拥塞控制限制，仅定位为可达性/统一代理出口。
  设计见 [socks5-data-path.md](socks5-data-path.md)。
- **2026-12-15**：新增常驻 TCP server（`server --control-socket`/
  `--start`/`--stop`、`send --server-socket`），本机 Unix socket 权限 0600，
  无新增控制面鉴权；串行会话、并发 attach 立即 busy、`--stop` 取消活动
  会话并保留续传状态；控制协议仍为 v3，一次性 `--stdio` 行为和默认路径
  不变。真实 OpenSSH 跨机 10 GiB 验证完成（2026-12-15）：--start/--stop、
  连续传输、busy、kill -9 sender/server 续传、stop 中断重启续传和一次性
  回归全部通过。设计见 [persistent-server.md](persistent-server.md)。
- **2026-12-15**：常驻 server 扩展 QUIC：`--transport tcp|quic|both`，
  `send --server-socket` 支持 `--protocol quic|auto`。每次 attach 会话独立
  生成 token、证书、UDP socket、QUIC endpoint/runtime，会话结束后显式关闭
  endpoint、join `both` 探测线程并释放全部引用，保证同一端口范围可立即
  复用；不复用跨会话 QUIC 连接或长期持有 endpoint。`auto` 在 `both` 下
  本机可用 BBR 时选 TCP，否则沿用 QUIC 握手探测；QUIC 数据面只走直连
  UDP。fake SSH e2e 通过（连续 QUIC 传输/续传、端口复用、both 切换、
  `--start` 参数转发）；真实 OpenSSH 跨机 10 GiB QUIC 验证完成（2026-12-15）：
  连续两次传输、busy、kill -9 sender/server 续传、stop/restart 续传和一次性
  64 MiB 回归均通过（约 212–230 MiB/s，SHA-256 一致）；每会话 QUIC
  endpoint 创建/清理开销已实测（N=1 创建约 0.8 ms，N=16 约 3.5–6.0 ms）。
  见 [persistent-server.md](persistent-server.md)。
- **2026-12-15**：P6（W2）主 A/B 完成并停止。统一受控原型 harness
  在 10G WAN 10 GiB N=1/4/8、repeat 3 交错下：quinn 0.11.12 BBRv1
  中位数 122.1/281.8/343.0 MiB/s；noq 1.7.0 BBRv3 为
  96.6/201.7/243.8（-20.9%/-28.4%/-28.9%）；s2n-quic 1.93.0 BBRv2
  为 98.0/195.5 / N=8 0/3 成功（-19.8%/-30.6%，N=8 均为 barrier
  超时），且旧内核发送端存在 UDP GSO 不兼容。主门槛未通过，按停止
  条件不运行回归矩阵、继续 quinn、不改产品代码/默认值/`auto`，
  不启动 P5。详见
  [P6 报告](../experiments/reports/m9-w2-p6.md)。
- **2026-12-16**：高带宽测试计划 10GE 阶段完成（v0.3.0 发布二进制、
  10 GiB 非周期随机 tmpfs 数据、一次性 `server --stdio`）：10GE LAN
  TCP+BBR/`auto` 正向 1121.1/1121.3、反向 1115.1/1114.9 MiB/s
  （接近 10GE 线速），QUIC N=1 216.5/229.0 MiB/s；10G WAN 正向
  6 条件（100/200 ms × 0.01/0.1/1%，netem 10gbit）TCP
  203.4/188.2/128.4/97.4/86.0/56.6、QUIC N=1
  169.0/141.6/110.1/97.7/80.0/62.9 MiB/s；`auto` 在新内核发送端
  全选 TCP+BBR；18/18 LAN 与 54/54 WAN 正式测量 `rc=0`、size/SHA
  通过、UDP 错误 0。未改产品代码/默认值；WAN 反向/老内核 CUBIC 和
  10GE 扩展扫描后由 2026-12-25/26 v0.9.0 混合内核补全矩阵完成，200GE
  待执行；50GE LAN 于 2026-12-18 完成，见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md)。详见
  [10GE 报告](../experiments/reports/m9-hb-10ge.md)。
- **2026-12-16**：常驻 server 与一次性 server 的 10GE 完整对照完成：
  常驻端使用 HEAD `9de8845` 静态 musl，按接收端/固定 transport 分组
  启动并串行复用，完成 LAN 双向 + WAN 正向 6 条件；常驻烟测 9/9、
  完整矩阵 72/72 正式测量 `rc=0`、size/SHA-256 通过、UDP 错误 0。
  与一次性 v0.3.0 结果相比，24 组中位数变化的中位数为 -0.06%
  （范围 -5.56% 到 +1.48%），无系统性吞吐差异；完整队列约 3 小时
  01 分 55 秒，与一次性两阶段活动耗时几乎相同。两臂二进制版本不同，
  严格同二进制配对 A/B 未执行；未改代码或默认值。详见
  [常驻 server 对照报告](../experiments/reports/m9-hb-10ge-persistent.md)。
- **2026-12-18**：高带宽测试 50GE LAN 阶段完成（HEAD `5cd8678` 静态
  musl、32 GiB 非周期随机 tmpfs、常驻单 server `--transport both`
  串行复用；测试期 bond `xmit_hash_policy=layer3+4`、CPU 绑定 NIC
  所在 NUMA，结束后恢复）。烟测 9/9、probe 12/12、正式 39/39 全部
  `rc=0`、size/SHA 通过；LAN 正向 TCP/`auto` 中位数 3678.5/3213.7
  MiB/s，反向 TCP 2182.6；QUIC N=1 正向 494.1，扩展扫描 N=1/4/8/16
  为 505.1/1695.4/2098.8/1916.1（N=16 出现大量 `UdpRcvbufErrors`）。
  4 个 pinned iperf3 进程链路基线 5616.7 MiB/s（约 47.1 Gbps），qsync
  尚未用满 50GE；正向 LACP slave 偏斜、单连接约 1 GiB/s、P32 接收端
  扩展为后续 profiling 方向；50GE 软件 netem 初测未通过（4 个 UDP
  iperf3 进程无 netem 1.29 GiB/s、加 netem 0.39 GiB/s）。未改产品
  代码或默认值。详见 [50GE 报告](../experiments/reports/m9-hb-50ge.md)。
- **2026-12-21**：50GE netem 可行性 v2 和接收端可行性诊断完成。v2 用
  自写 UDP GSO 生成器验证 `netem delay 100ms loss 0.01% limit 1000000
  rate 50gbit` 在 qdisc 层可承载约 50Gbps（发送 51.6Gbps、qdisc 87
  丢弃）；接收端诊断发现无 GRO/未均衡流时接收端在约 42–44Gbps 饱和，
  源端口均衡流 + UDP GRO 下无 netem 基线达到 47.0Gbps（约 48.4Gbps
  wire）、0–0.002% 丢包。但 netem 50Gbit delay/rate 下仍有 qdisc 之外
  约 0.03–0.2%（47Gbps 报价）和约 2.2%（52Gbps 报价）发送侧/链路损失，
  且丢包以约 64KB GSO 聚合包为单位（46 分段；低速率 506 分段=11×46）。
  50GE WAN 正式矩阵暂不启动，当时待定位发送侧突发丢包并确认丢包语义
  （同日 txdiag 已完成定位，见下条）。详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md)。
- **2026-12-21（TX 定位）**：对 50GE netem 发送侧突发丢包做完整
  qdisc/ethtool/sysfs 账目定位。8 个试例账目闭合：总丢失 = netem
  0.01% 配置的 GSO skb×46 + A 叶子 `fq_codel` CoDel AQM 丢弃
  skb×46 + B `rx_discards_phy`（残差 0/-1 分段）。叶子丢弃
  `drop_overlimit=0`/`drop_overmemory=0`/`ecn_mark=0`，分布在 A 全部
  16 个活跃 TX queue（tx-0..15）；A mlx5 TX 驱动丢弃/错误均为 0。
  `limit=100000`/`memory_limit=512MB` 仍有 230 个 skb 丢弃，
  `target=50ms`/`interval=500ms` 或 `pfifo` 叶子丢弃为 0；关闭 AQM 后
  剩余 0.025–0.029% 为 netem GSO 46 分段丢包 + B PHY 丢弃
  （0.014–0.019%），baseline 亦有 0.037–0.076% B PHY 丢弃；B 主机栈
  UDP/softnet/rx_dropped 为 0。50GE WAN 正式矩阵仍暂不启动。未改
  产品代码/默认值。详见 [50GE 报告](../experiments/reports/m9-hb-50ge.md)。
- **2026-12-22（50GE LAN 性能优化）**：完成基线复现与插桩 profiling、
  tmpfs 4 GiB 微基准、8/32 GiB ext4/tmpfs mmap 写路径对照、checkpoint
  16/64/256 MiB 对照、本地存储评估及 32 GiB tmpfs bond 流均衡实验
  （raw 见 `m9-hb-50ge-perfdiag-20261221/`、`...-prof/`、
  `m9-hb-50ge-perfbench-20261222/`、`m9-hb-50ge-diskopt-20261222/`、
  `m9-hb-50ge-diskopt2-20261222/`、`m9-hb-50ge-balance-20261222/`）。
  profiling 确认 tmpfs 端到端固定开销为 32 GiB `fallocate` 预分配
  （7.7–10.7 s），高并行主瓶颈是接收端同 inode 并发 pwrite 争用
  （P16/P32 `write_data` 占 worker 约 79%/90%）；微基准同文件 pwrite
  平台 3.5–3.7 GiB/s、独立文件 7.5–8.2 GiB/s、mmap memcpy T8–16
  10.4–10.8 GiB/s。实验中加入 mmap 写路径（`fileio.rs`/`receiver.rs`；
  仅 tmpfs 有收益，ext4 回退 6–9%，未验证 NVMe，随后已移除并恢复
  `pwrite`）和直连 TCP bond 自适应流均衡
  （`flow_balance.rs`/`client/transport.rs`；`layer3+4`/未知策略按源端口探测均衡，
  `layer2+3`/`layer2` 等策略检测后回退）。32 GiB tmpfs 均衡后
  FWD-F4/P8/P16/P32 中位 3193.9/4881.2/5234.2/4278.3 MiB/s（较基线
  +7.9%/+6.4%/+4.2%/+6.4%），REV-P8 4382.0（+26.4%），slave 占比约
  50/50；P16 约 iperf3 基线 5616.7 MiB/s 的 93%。当前节点为
  SATA/SAS-RAID 盘阵（写 0.4–0.6 GB/s），
  无本地 NVMe/网络存储，不适合 50GE 存储到存储测试；cp16/cp64 交错
  重复等环境专项暂不启动；通用 commit 等待流水线原型已完成，见下条。
  协议、默认并行度和 `auto` 策略未改；fmt/clippy/workspace 测试通过。
  详见 [50GE 报告](../experiments/reports/m9-hb-50ge.md)。
- **2026-12-25（C2 写路径产品化，C1 移除）**：将 C2 同 inode 对齐
  `O_DIRECT` 从 `QSYNC_WRITE_MODE=c2` 原型升级为正式 CLI
  `--write-mode buffered|direct`（默认 buffered）；`send --write-mode
  direct` 透传一次性 server，常驻 server 在启动时固定且
  `send --server-socket` 拒绝非默认值；接收端保留不支持 FS/非对齐
  尾块/单 worker 回退和运行时降级，`ReceiverStats.write_mode` 与实际
  日志记录生效模式，回退时告警。C1 单写者原型、相关常量/测试与
  `QSYNC_WRITE_MODE` 环境变量一并移除；协议、meta、checkpoint/续传
  语义和默认值不变；fmt/clippy/workspace 测试（217 项）通过。8 GiB
  产品路径小验证（NVMe XFS/ext4 P4/P8/P16、tmpfs P8，warmup 1 +
  measured 3）全部通过：XFS direct 相对 buffered +229.7%–248.1%、ext4
  +179.1%–206.4%，接收端 sys CPU 大幅下降；tmpfs 自动回退且 -0.0% 无
  退化；一次性 direct smoke、常驻启动参数固定和拒绝检查、XFS/ext4
  P8 `kill -9` 续传均通过；raw 见 50GE 报告 §7.19 和
  `experiments/results/m9-nvme-c2-product-20261225/`。C3 不启动。
- **2026-12-25（50GE 最小回归与 commit 流水线真实磁盘 A/B）**：
  - 50GE 当前静态 musl 二进制（C2 产品化版本 SHA `1b46d6ed...`）
    5 次 measured 全部 `rc=0`/size/SHA 通过：LAN 默认 TCP 3191.0、
    LAN 调优 QUIC N8 P32 I2 1244.6、LAN 调优 TCP P16+BUF32 direct
    回退 2846.6、WAN 调优 TCP D100/P001 2669.7、WAN 调优 QUIC
    D100/P001 1363.4 MiB/s；WAN 与 16h 基线基本一致，LAN 绝对值偏低
    属本会话/单轮变化（P1/P1B A/B 已排除代码回归）。tmpfs direct 回退
    日志 `requested_write_mode=direct`、`effective_write_mode=buffered`
    与告警验证通过（`lan-direct` phase 因测试脚本未剥离 ANSI 颜色码
    被标失败，属误报）。raw：
    `experiments/results/m9-hb-50ge-r1-20261225/`。
  - commit 流水线 NVMe 8 GiB A/B（独立 NVMe、XFS/ext4、P8、
    buffered/direct、warmup 1 + measured 3，current vs 同一 HEAD 仓库外
    关闭流水线 control）32 行全部通过：buffered 模式 XFS 1944.3 vs
    1436.7 MiB/s（+35.3%）、ext4 1191.1 vs 1058.0 MiB/s（+12.6%）；
    direct 模式 XFS 6847.4 vs 6844.7（0.0%）、ext4 3351.1 vs 3326.3
    （+0.7%）；SHA 与 direct fd 检查通过。结论：保留当前 `receiver.rs`
    commit 流水线，不回退、不继续调参、不修改默认 checkpoint。raw：
    `experiments/results/m9-nvme-pipeline-ab-20261225/`。
  - 后续：不再启动新优化方向；10GE 扩展/反向/老内核补全矩阵已于
    2026-12-25/26 完成（见下条），50GE NVMe 存储到存储与 200GE 受环境
    限制暂不启动；详见 50GE 报告 §7.20 和 §8。
- **2026-12-25/26（10GE v0.9.0 混合内核补全矩阵完成）**：在两台 10GE
  直连测试机（新内核 5.4.17 UEK/BBR、老内核 3.10.0/CUBIC）上使用
  v0.9.0 发布二进制（SHA-256 `ef2dd8e9...`）、10 GiB 非周期随机
  tmpfs 数据、一次性 `server --stdio` 默认参数（`--write-mode buffered`），
  远端后台连续队列约 15 小时 58 分完成 10 个阶段，**158 measured 全部
  `rc=0`/size/SHA 通过，50 warmup 全部 `rc=0`/size 通过**（runner 仅对
  measured 校验 SHA-256）。LAN 默认 TCP/`auto` 正向
  1121.0/1121.2、反向 1115.1/1114.6，QUIC N=1 正向 222.7、反向
  226.5；LAN 扫描 TCP P1/P32 正向 891.5/1121.1、反向 1086.7/1119.0，
  QUIC N4/N8 正向 500.0/609.5、反向 701.1/1080.4（正向多连接老内核
  接收端 `UdpRcvbufErrors` 2.58–3.52M，反向基本为 0）。WAN 正向 6
  条件 TCP+BBR 202.9/188.4/128.8/97.2/85.7/56.2、QUIC N=1
  169.9/142.6/108.4/97.3/83.1/58.8，`auto` 全选 TCP+BBR（与 v0.3.0
  基线一致，除 D200/P1 QUIC -6.5% 外差异在 ±4% 内）。WAN 反向 `auto`
  全选 QUIC（RTT 102/202 ms、握手丢包 0），`quic`/`auto` 为
  147.8/144.6、146.4/144.8、124.6/124.0、111.6/111.3、81.8/82.3、
  65.6/65.6；老内核 CUBIC 反向快速点 D100/P001 135.5、D200/P001 64.6，
  慢速点 D100/P01 8.4、D100/P1 1.8、D200/P01 5.6、D200/P1 1.0
  （1% 丢包下约为 QUIC 的 1/65–1/69）。未改产品代码/默认值；raw：
  `experiments/results/m9-hb-10ge-v090-20261225/`，配置
  `experiments/configs/m9-hb-10ge-v090.json`；详见
  [10GE 报告](../experiments/reports/m9-hb-10ge.md) §10。
- **2026-12-26（10GE v0.9.0 收尾验证）**：在 10GE 环境下线前用 v0.9.0
  发布二进制完成三阶段后台队列（约 27 分 18 秒，全部 `rc=0`）：
  (1) 常驻 server 最小回归 11 measured + 11 warmup（LAN 正反向
  `tcp/quic/auto`、WAN 正向 D100/P01 `tcp/quic/auto`、WAN 反向
  `quic/auto`，10 GiB），measured 全部 `rc=0`/size/SHA 通过，吞吐相对
  一次性 server 为 -2.1%～+1.8%，`auto` 选择一致（LAN 正向/WAN 正向
  选 Tcp+BBR、LAN 反向选 Tcp RTT 2.394 ms、WAN 反向选 Quic RTT 102.476 ms）；
  (2) SSH/SOCKS5：`--data-path ssh` 1 GiB 165.1 MiB/s；本机 OpenSSH
  `ssh -N -D` 真实 SOCKS5 代理 1 GiB 162.7 MiB/s；SOCKS5 24.4% 时
  kill -9，重跑续传复用 8 chunks（128 MiB）、166.8 MiB/s，均 SHA 通过；
  (3) iptables：接收端临时 DROP `41011:41020`（限发送端源地址）时
  `--data-path direct` 返回 rc=4 连接超时且目标未生成，`--data-path auto`
  回退 SSH 隧道成功（165.6 MiB/s，日志含 `falling back to SSH data
  tunnel`），允许端口 41200 直连 1115.3 MiB/s；规则已删除且
  `iptables -S INPUT` 与基线一致。未做/受限：双端新内核 10GE（老内核节点
  仅 3.10）、跨机 IPv6（仅 link-local）、SOCKS5 认证/远端/异常/独立代理
  基准、硬件防火墙/云安全组；10GE CUBIC 慢速点保持 n=1。raw：
  `experiments/results/m9-hb-10ge-v090-closing-20261226/`（101 文件，
  `SHA256SUMS` 通过）；详见
  [10GE 报告](../experiments/reports/m9-hb-10ge.md) §11。
- **2026-12-22（后续取舍）**：按“通用工具功能和正确性优先”原则，
  50GE 完整 LAN 复测与矩阵脚本、50GE WAN qdisc/GSO/PHY 决策及正式矩阵、
  NVMe 存储到存储矩阵、bond/LAG 策略扩展验证与多常驻 server 并发实验、
  环境专项 checkpoint 参数扫描暂不启动；mmap 写路径已移除，不做
  tmpfs/ramfs 专项门控。等环境/硬件可用且有明确需求时再评估。详见 §10.5。
- **2026-12-22（通用 commit 等待流水线原型）**：`receiver.rs` 中 worker
  完成 chunk 后只登记 pending（含所属连接）并继续读取下一 chunk，不再
  阻塞等待提交；commit coordinator 在 `fdatasync → bitmap → meta`
  持久化完成后，通过各连接共享 writer 发送 `ACK_COMMIT`。帧格式、控制
  协议、默认 checkpoint 参数和 ACK 持久性顺序均不变；提交触发保留
  bytes/interval/all_done，并以无活跃接收 chunk 替代原 `waiting_workers`
  触发，避免单连接或小 chunk 额外等待。新增 loopback 测试覆盖
  coordinator ACK 解除 `inflight=1` 阻塞、`inflight=2` 多 chunk 流水线
  以及 ACK 前 meta 已持久化；fmt/clippy/workspace 测试通过。该原型
  暂未做 50GE/NVMe 性能复测，不调整默认值。
- **2026-12-22（flow_balance 最小安全回退验证）**：为 `flow_balance.rs`
  补充最小安全回退单测；将 bond 检测/探测决策和单连接尝试拆成可注入
  私有函数，生产路径行为不变。覆盖单连接跳过、无 bond、`layer2+3`/
  `layer2` 不支持策略不探测、探测失败/无 slave 变化回退、源端口冲突
  回退 ephemeral 连接、均衡成功返回目标连接数，以及真实连接失败返回
  `Failed` 而非误报 `None`。不扩展 LAG 策略或并发 server；fmt/clippy/
  workspace 测试通过。
- **2026-12-22（已有 50GE 原始数据通用瓶颈提取）**：只读汇总已有 raw，
  不新增实验、不改产品代码或默认值。确认的通用项：接收端同 inode 并发
  `pwrite` 争用（微基准同文件 3.5–3.7 vs 独立文件 7.5–8.2 GiB/s；
  profiling P16/P32 `write_data` 占 worker 约 79%/90%，但慢盘会掩盖，
  NVMe 待验证）；真实存储上 `fdatasync`/checkpoint 串行成本（单次 ext4
  cp64 约 +7–8%，噪声 ±4–5%，commit 流水线需磁盘路径验证）；QUIC
  用户态与多连接接收缓冲（N=1 494–505、N=8 2098.8、N=16 1916.1 MiB/s，
  N=16 `UdpRcvbufErrors` 242222 次）。tmpfs `fallocate` 7.7–10.7 s 为
  环境特有且 sparse 更慢，保留预分配；bond 均衡结果基于 mmap 候选二进制，
  不能直接代表 `pwrite` 产品路径。后续优先常规磁盘/NVMe 最小验证准备；
  详见 [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.5。
- **2026-12-22（常规磁盘/NVMe 路径最小验证）**：在独立 NVMe 节点完成
  单机 loopback 最小验证（2×NVMe RAID0 + XFS 目标、tmpfs 源、8 GiB
  非周期随机数据，当前 HEAD `35cb0e7` 静态 musl，默认 `pwrite` 与
  commit 流水线，TCP 直连 loopback；raw 见
  `experiments/results/m9-nvme-min-20261222/`）。确认同 inode 并发写
  争用在 NVMe/XFS 上复现：4 GiB 微基准同文件 `pwrite` T1–T32 约
  2.15–2.25 GiB/s 且 sys CPU 随 T 增长，独立文件 T8/T16 达
  14.5–19.6 GiB/s、sys 约 1.8–2.7 s；qsync loopback P1/P4/P8/P16 为
  1180.7/1665.5/1847.0/1774.9 MiB/s，接收端 sys CPU 6.67→65.11 s、
  user CPU 基本不变，P16 平均约 14.4 核（绑定 48 逻辑 CPU），非 CPU
  饱和。8 GiB kill -9 续传（26.7% 后 151 chunks 续传、SHA-256 一致、
  无 sidecar）和提交不变量通过；XFS 上 `fallocate` 近零开销，16 MiB
  块 `fdatasync` 中位约 4.05 ms/次，sparse pwrite 与预分配相近；保留
  预分配，不采用 mmap，不改默认值或产品代码。结论只代表单机 NVMe
  RAID0/XFS，不涉及 50GE 网络或存储到存储矩阵；减少同 inode 并发写/
  合并写是现有证据支持的通用候选，尚未实现或启动。详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.6。
- **2026-12-22（接收端写路径优化方案，设计草案）**：基于 §7.5/§7.6
  证据整理候选方案与分阶段验证计划，新增
  [write-path-optimization.md](write-path-optimization.md)。比较现状
  `pwrite`、单写者/写合并、同 inode 直接 I/O 探测、多分片暂存+最终原子
  合并；先做 Phase 0 机制/合并微基准（同 inode 直接 I/O 并行扩展、
  S=4/8 分片写入与 `fdatasync`、reflink/`copy_file_range`/普通拷贝合并），
  再决定是否原型实现；不采用 mmap/sparse，不改协议、meta、默认值或
  产品代码。当前仅为设计草案；Phase 0 执行结果见下一项。
- **2026-12-22（接收端写路径 Phase 0 微基准）**：在独立 NVMe 节点完成
  同 inode `O_DIRECT`、尾块/FS 探测、16 MiB checkpoint `fdatasync`、
  S=4/8 分片写入/提交与 8 GiB 合并微基准。同 inode `O_DIRECT`
  T1–T16 约 6.7–7.0 GiB/s，与独立文件 direct 约 6.6–7.2 GiB/s
  同水平（同文件 buffered 约 2.2 GiB/s）；sys CPU T16 25.73→0.29 s；
  16 MiB checkpoint `fdatasync` 中位 0.04 ms（XFS）/0.13 ms（ext4）；
  ext4 支持直接 I/O，tmpfs `open(O_DIRECT)` 返回 `EINVAL` 需回退；
  尾块非对齐直接写返回 `EINVAL`，buffered 回退或对齐填充+`ftruncate`
  均成功。分片 S=8 buffered 写入约 15.6 GiB/s，但分片 `fdatasync`
  吞吐约 3.5–3.9 GiB/s；XFS reflink/`copy_file_range` 合并近零成本，
  ext4/tmpfs 需真实拷贝和约 2× 临时空间。判定 C2 优先进入 Phase 1
  原型，C3 保留回退；未改产品代码、协议、meta 或默认值。raw 见
  `experiments/results/m9-write-path-phase0-20261222/`，详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.7 和
  [write-path-optimization.md](write-path-optimization.md)。
- **2026-12-23（C1 单写者/写合并 50GE tmpfs A/B，负结果）**：用同一
  静态 musl 二进制（HEAD `d1066f4`）对比默认 buffered 与
  `QSYNC_WRITE_MODE=c1`，32 GiB tmpfs、P4/P8/P16/P32 正向 + REV P8、
  repeat 3。两臂全部 `rc=0`/size/SHA 通过，但 C1 中位数相对 buffered
  回退 38.7%–46.7%（正向 C1 1592–1853 vs buffered 2598–3328 MiB/s；
  REV P8 1259 vs 2362 MiB/s）；接收端 P16/P32 sys CPU 下降但 user CPU
  上升、吞吐不随并行度扩展。判定 C1 不进入默认路径、不优先调优，保留
  opt-in 原型；C2 仍为 Phase 1 优先候选。raw 见
  `experiments/results/m9-hb-50ge-c1-20261223/`，详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.8 和
  [write-path-optimization.md](write-path-optimization.md)。
- **2026-12-23（C2 同 inode 对齐 O_DIRECT 原型 NVMe A/B 与 50GE tmpfs 回退回归）**：
  实现 opt-in C2 原型（`QSYNC_WRITE_MODE=c2`，默认仍 buffered），同
  静态 musl 二进制对比 buffered/c2。8 GiB loopback、warmup 1 +
  measured 3、run1 SHA：NVMe/XFS 的 P4/P8/P16 由
  1703.8/1822.4/1748.6 升至 6418.0/6962.7/6846.5 MiB/s
  （+276.7%/+282.0%/+291.5%），P1 1147.2→1150.6；同节点 NVMe/ext4
  由 1204.8/1223.2/1123.8 升至 3365.3/3353.1/3350.4 MiB/s
  （+179.3%/+174.1%/+198.1%）；接收端 sys CPU 大幅下降，server RSS
  增加约 parallel×1 MiB；XFS/ext4 `kill -9` 续传（跳过已提交
  112/59 chunks）、SHA、无 sidecar 和 direct fd 通过。50GE tmpfs 8 GiB
  小矩阵（FWD P4/P8/P16 + REV P8）自动回退 C0，与 buffered 差异
  -0.3%–+1.2%。判定 C2 原型在已测 NVMe 环境显著正收益且 tmpfs 无
  可见回退，但慢盘/网络 FS 兼容未覆盖；默认仍 buffered，保留 opt-in，
  默认化及 C1/C3 去留待决策。raw 见
  `experiments/results/m9-nvme-c2-20261223/`、
  `experiments/results/m9-nvme-c2-ext4-20261223/`、
  `experiments/results/m9-hb-50ge-c2-regress-20261223/`，详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.9 和
  [write-path-optimization.md](write-path-optimization.md)。
- **2026-12-24（50GE WAN 仿真基线：leaf/PHY 与 6 条件）**：用 UDP GSO
  诊断收发器完成 7 个 leaf、9 个 PHY/ring 和 13 个 6 条件试例（非
  qsync）。`pfifo`/`aqmoff` 叶子丢弃为 0，默认 `fq_codel` 仍有 AQM
  丢弃；B 端 ring 8192 明显恶化（无 netem 丢包 5.8062%），保持 1024；
  预热后无 netem baseline 为 0/0/164 帧。6 条件（100/200ms ×
  0.01%/0.1%/1%，`rate 50gbit`）均可运行，总丢包约为 netem 注入 +
  B 端约 0.003%–0.018% `rx_discards_phy` 底噪，max gap 46/92/138，
  体现 GSO 46 分段粒度。判定仿真 6 条件基线可用，PHY 底噪和 GSO 粒度
  作为环境限制单列，不继续做 NIC 专项调参；随后完成 qsync 产品路径
  烟测并启动正式 WAN 矩阵（见下条）。raw 见
  `experiments/results/m9-hb-50ge-wan-sim-20261224/`，详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.10。
- **2026-12-24（50GE WAN qsync 烟测通过、正式矩阵中止并转入单轮探索）**：
  在同一 `100ms + 0.01% + 50gbit` 条件下，1 GiB 与 32 GiB 烟测均
  `rc=0`、size/SHA 通过，`--protocol auto` 选择 TCP+BBR，32 GiB 为
  `205.7 MiB/s`，两 slave 约 50/50；测试后 qdisc/bond 恢复。随后启动
  `m9-hb-50ge-wan.json` 正式前向矩阵（6 条件 × `tcp`/`quic`/`auto`，
  warmup 1 + measured 3，32 GiB，默认 `parallel=8`、
  `quic_connections=1`、常驻 `both` server）；矩阵于 04:25Z 按计划中止
  （18/18 warmup、20/54 measured，已有结果指向窗口受限），partial raw
  见 `experiments/results/m9-hb-50ge-wan-formal-partial-20261224/`；烟测
  raw 见 `experiments/results/m9-hb-50ge-wan-smoke-20261224/`，详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.11 及后续优化记录。
- **2026-12-24（50GE WAN 单轮优化探索 round 1/2）**：在
  `100ms/0.01%/50gbit`、8 GiB 单次条件下，round 1 测得默认 sysctl 下
  TCP P16/P32 为 398.0/772.9 MiB/s（P8 205.1，近线性）、QUIC
  N2/N4/N8 为 486.0/777.7/908.9 MiB/s（N4 后次线性，bond 分布偏斜，
  UDP 错误 0）；round 2 临时把两端 `tcp_wmem/tcp_rmem` 最大值升到
  32 MiB，TCP P8/P16 达 1058.3/1835.1 MiB/s（约 5.16×/4.61×），
  两 slave 50/50、CPU 低，确认默认 TCP socket buffer 上限为主要限制；
  测试后 sysctl/bond/leaf 全部恢复。随后实现可选通用
  `--tcp-socket-buffer` 选项（见下条），默认未启用。raw 见
  `experiments/results/m9-hb-50ge-wan-opt1-20261224/`、
  `...-opt2-20261224/`，详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.12–§7.13。
- **2026-12-24（通用 TCP socket buffer 选项 `--tcp-socket-buffer`）**：
  按 §7.12 归因结果增加显式可选参数，默认不设置并保持 OS TCP 自动调优；
  仅指定时对 TCP 数据 socket 请求 `SO_SNDBUF`/`SO_RCVBUF`：发送端在建立
  stream 后设置，server 在发送 `ready` 前设置 TCP listener（accepted socket
  继承），一次性 server 由 `send` 透传，常驻 server 接收侧由启动参数固定、
  `send --server-socket` 同名参数设置发送侧；内核截断/失败时告警，`--verbose`
  记录实际生效值，不修改 sysctl。该选项不影响 QUIC，也不计入
  `--memory-limit` 进程预算。fmt/clippy/workspace 218 测试（含新增 CLI、
  socket buffer helper、one-shot/persistent e2e）通过；默认行为和协议未变。
  产品路径 50GE WAN 小覆盖已完成（见下条）。
- **2026-12-24（50GE WAN 产品路径 TCP socket buffer 小覆盖 round 3/4）**：
  用含 `--tcp-socket-buffer` 的静态 musl 二进制（SHA-256 `24a7ba4a...`）
  在 `100/200ms × 0.01%/0.1%/1%`、8 GiB 单次条件下验证，系统
  `tcp_wmem/tcp_rmem` 保持默认 4/6 MiB（runner 仅设置/恢复 core
  `rmem_max/wmem_max=256MiB`）。P16+BUF32 依次为
  2086.8/1906.7/1423.1/1200.4/1066.8/778.5 MiB/s，相对正式矩阵默认
  TCP P8（205.1/190.7/131.0/97.3/86.6/57.5）约 10–13.5×；P8+BUF32 在
  100/200ms 0.01% 为 1458.2/741.2 MiB/s。全部 rc=0/size/SHA 通过，
  UDP 错误 0，CPU 61.7–249.7%，D100-P01 记录 `recv_rx_drop=6239`（其余
  0）；8 GiB 单次结果受建连/ramp 影响，非完整正式矩阵结论；raw 见
  `experiments/results/m9-hb-50ge-wan-opt3-20261224/`、
  `...-opt4-20261224/`，详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.13–§7.14。
- **2026-12-24（50GE WAN QUIC 32 GiB 稳态探索 round 5）**：同二进制、
  `100ms/0.01%/50gbit`、32 GiB 单次、`parallel=32`，默认 chunk 8 MiB/
  inflight 1/UDP buffer 64 MiB；QUIC N4/N8 分别为 988.2/1110.0 MiB/s
  （传输段 33.160/29.520 s，全部 rc=0/size/SHA 通过）。相对 round 1
  8 GiB 短跑提高 27.1%/22.1%，但 N8 相对 N4 仅 +12.3%、仍约 1 GiB/s，
  扩展次线性；CPU 约 3–3.8 核未饱和、UDP rcvbuf/sndbuf 错误与 rx/tx
  drop 为 0，N4 slave 50/50、N8 62.6/37.4（总吞吐约 9 Gbps 未接近
  单 slave 25GE 上限）。下一步优先用现有 `--inflight-chunks 2` 验证每
  stream inflight=1 等待 ACK 的影响（32 GiB、N4/N8 单次）；仍平台化再
  评估 N16、较大 `--quic-udp-buffer` 或窗口原型；默认值暂不修改。raw 见
  `experiments/results/m9-hb-50ge-wan-opt5-20261224/`，详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.15。
- **2026-12-24（50GE WAN QUIC `--inflight-chunks 2` 探索 round 6）**：
  `100ms/0.01%/50gbit`、32 GiB 单次、`parallel=32`、chunk 8 MiB、
  inflight=2；QUIC N4 977.6（与 opt5 988.2 持平）、N8 1346.9 MiB/s
  （相对 opt5 1110.0 +21.3%，传输段 29.520→24.328 s），全部
  rc=0/size/SHA 通过。与每连接 32 MiB 窗口模型一致：N4 8 streams/conn
  已填窗，N8 4 streams/conn 需 inflight=2 才填窗；N8 仍约为窗口上限
  2560 MiB/s 的 53%。代价为 N8 sender/recv CPU 480.1%/696.5%（约
  7 核 recv）、RSS 357.8/409.7 MiB、recv UDP rcvbuf 错误 2345（N4
  24）；slave N4 25.3/74.7、N8 62.4/37.6。下一步可选 N8 inflight=4
  或两端 UDP buffer 128 MiB 小探索，随后收敛 QUIC 调参并转向稳态验证/
  正式矩阵或窗口实现评估；默认值暂不修改。raw 见
  `experiments/results/m9-hb-50ge-wan-opt6-20261224/`，详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.16。
- **2026-12-24（16 小时后台矩阵完成：WAN 默认/调优矩阵与 LAN 全量回归）**：
  2026-12-24T06:35Z 启动、16:40Z 完成（约 10 小时 05 分），Phase
  A1/A2/B1/B2/C/D 合计 183 measured + 61 warmup 全部 `rc=0`/size 通过，
  measured 全部 SHA 通过；raw 归档到
  `experiments/results/m9-hb-50ge-wan-16h-20261224/`（含 `raw_notes.md`
  和 `SHA256SUMS`），测试后环境已恢复、自建 `/dev/shm` 目录已清理。
  主要结果：调优 TCP P16+BUF32 6 条件 884.7–2643.9 MiB/s（默认 TCP
  12.48–16.42×，P16 稳态 2637.4 优于 P32 2191.9）；调优 QUIC
  N8+I2 6 条件 578.4–1358.7 MiB/s（默认 QUIC 5.31–7.67×，inflight=4
  与 UDP 128 MiB 均无吞吐收益，UDP 128 仅消除 rcvbuf 错误），调优 TCP
  在全部条件高 1.53–1.93×；默认 WAN 正式矩阵中 QUIC N1 全条件高于
  TCP P8，`auto`（42/42 跨 B1/C/D）全部选 TCP+BBR；LAN 全量回归当前
  二进制 TCP REV +13.9%、FWD +1.8%、P8 +15.4%，但 QUIC N8/N16
  相对 12-18 基线 -8.7%/-12.6%、TCP P32 -6.0%，需旧/新二进制 A/B
  归因。下一阶段建议：① 先做 LAN 小覆盖 A/B 归因（区分 commit 等待
  流水线/其他代码改动与环境差异）；② 若继续提升 QUIC，做有界
  flow-control window（当前 32/8 MiB）opt-in 实验后再决定是否产品化，
  否则冻结 QUIC 在 N8+`parallel=32`+`inflight=2`；③ 将显式高 BDP
  调优用法写入用户指南，保持默认值/`auto` 不变；后续评估 C2 `O_DIRECT`
  产品化等通用功能。50GE NVMe 存储到存储和 200GE 仍暂不可做。详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.17 和 §8、
  [高带宽计划](../experiments/reports/m9-high-bandwidth-plan.md) §5.4。
- **2026-12-25（50GE 最小验证 P1/P1B/P2 与显式调优文档化）**：
  P1/P1B 用旧二进制 `a018e949...` 与当前二进制 `24a7ba4a...` 在
  50GE LAN 做同轮 A/B（16 GiB 三 case 与 32 GiB QUIC N8/N16，全部
  `rc=0`/size/SHA 通过）：new/old 差异为 -1.5%/-3.9%/+0.4%（16 GiB）
  与 -1.5%/+0.8%（32 GiB），未复现 D 的 -8.7%/-12.6%，默认路径无
  代码回归；本会话 QUIC 绝对吞吐约 1.24–1.37 GiB/s 低于 12-18/D，
  属会话/节点状态差异。P2 QUIC 流控窗口原型（仓库外
  `QSYNC_QUIC_WINDOW_MIB`，100ms/0.01%/50gbit、16 GiB、N8 P32
  inflight=2）对比窗口 32/8/32、64/16/64、128/32/128 MiB，measured
  中位数 1294.4/1176.1/1171.3 MiB/s，放大窗口无收益（-9.1%/-9.5%）
  且内存与 UDP rcvbuf 错误增加；冻结 QUIC 调参，不新增
  `--quic-window`，推荐 `--quic-connections 8 --parallel 32
  --inflight-chunks 2`。显式高 BDP 调优（TCP `parallel=16` +
  `--tcp-socket-buffer 32MiB`；QUIC 上述参数）已写入用户指南，默认值/
  `auto` 不变；C2 `O_DIRECT` 产品化与 commit 流水线真实磁盘验证当时保留
  为后续通用功能（C2 产品化同日完成，见下条）。raw 归档：
  `experiments/results/m9-hb-50ge-p1-lan-ab-20261225/`、
  `...-p1b-lan-32g-ab-20261225/`、
  `...-p2-quic-window-20261225/`；详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.18 和 §8、
  [高带宽计划](../experiments/reports/m9-high-bandwidth-plan.md) §5.4。
- **2026-12-22（SSH 数据通道方案评审与适度优化）**：方案评审确定继续采用
  独立 `ssh -N -L` 隧道，不复用控制 SSH stdio；隧道复用现有 sshd 端口，
  不需要新增 SSH 服务端端口，作为可达性保底不做多隧道或控制协议改造
  （2027-01-02 已另按 [ssh-data-channel.md](ssh-data-channel.md) §10 实现
  send 固定最多 3 条多隧道，见下条）。
  隧道显式设置 `Compression=no`，Linux 上对 `ssh` 子进程设置
  `PR_SET_PDEATHSIG=SIGTERM`，避免发送端被 SIGKILL 后遗留 `ssh -N`。
  容器内真实 OpenSSH 和跨机 10GE 验证通过：显式隧道、`auto` 回退（SSH
  config 别名）、`ProxyJump`、`AllowTcpForwarding=no` 错误路径、1 GiB
  kill -9 续传和 10 GiB 传输（163.0 MiB/s）。详见
  [ssh-data-channel.md](ssh-data-channel.md)。
- **2026-12-30（SSH pull 型 `qsync receive` 最小设计、实现与验证）**：
  面向“只有接收端能发起 SSH、数据端口不可直连”的受限网络场景，新增
  SSH pull 型 `qsync receive`。接收端
  `qsync receive <user@host:/path> <local-dest>` 主动 SSH 到源端，运行
  隐藏 `qsync sender --stdio`；控制协议 v3、56 B 帧、checkpoint 和续传
  语义不变，数据仍走独立 TCP 并通过同一 SSH 的
  `-R 127.0.0.1:R:127.0.0.1:L` 反向转发。不采用控制 stdio 混传数据，
  不新增 QUIC/SOCKS5/常驻/自动重连；本地 `dest_path`/`overwrite` 强制
  覆盖远端 `FileInfo`，listener 只绑 loopback，源端 sshd 需允许 remote
  forwarding。改动集中在 `crates/qsync`（`receive.rs` 新增，
  `session.rs`/`client.rs`/`server.rs`/`ssh.rs`/`cli.rs` 适配），
  `qsync-core` 控制协议和 checkpoint/帧不变；用户指南和实现规格已同步。
  fake SSH e2e 覆盖正常/续传/覆盖/转发拒绝/端口重试/源缺失，真实 OpenSSH
  容器验证 128 MiB SHA、512 MiB kill -9 续传和 `AllowTcpForwarding=no`
  错误路径；跨机真实网络和 1 GiB 以上吞吐基准待验证。定位为受限网络保底，
  不替代直连 qsync server/QUIC；与 §2.4 无 SSH 独立 receive 分开。详见
  [ssh-data-channel.md](ssh-data-channel.md) §9。
- **2027-01-02（`qsync receive` 数据通路自适应优化设计与阶段 1）**：复查
  通用方案并记录于 [receive-data-path-optimization.md](receive-data-path-optimization.md)：
  默认 `--data-path ssh` 之外增加 `direct`/`auto` 直连 TCP/QUIC、复用 send
  的 `flow_balance`/BBR/QUIC 多连接/socket buffer 和 `--write-mode direct`。
  阶段 1 已实现 `--data-path`、`--protocol`、`--quic-*`、
  `--tcp-socket-buffer`、`--port-range`、`--data-bind`、`--data-host` 与
  共享连接栈，默认 ssh 行为不变；fake SSH e2e 覆盖直连/QUIC/auto 回退/
  转发禁用直连/续传/端口范围。详见 [ssh-data-channel.md](ssh-data-channel.md)
  §9.10。
- **2027-01-02（`qsync receive` 阶段 2：固定反向 SSH 多承载）**：按简化
  方案实现 `--ssh-carriers auto|1|2|3`（默认 `auto = min(3, parallel)`，
  显式 N 须 `N <= parallel`，仅 ssh/auto 生效，direct/QUIC-only 不建反向
  承载）。主 SSH 承载控制 stdio 与承载 1，额外承载使用独立 `ssh -N -R`
  （复用 `--ssh`/ProxyJump、`Compression=no`、`ExitOnForwardFailure=yes`、
  Linux `PR_SET_PDEATHSIG`），启动 300 ms 稳定检查、端口冲突最多重试 3
  次、失败降级到已建立承载并清理全部子进程；隐藏 sender 接收重复
  `--connect` 并按 `i % N` 轮询 `parallel` 条流。不改 `qsync-core`、控制
  协议 v3、帧、checkpoint/meta 或续传语义；不做运行时增益扩容。fake SSH
  e2e 覆盖单隧道、auto 裁剪/上限 3、5 流 2/2/1 分布、N>parallel 参数
  错误、额外承载降级/端口重试、auto 回退/直连、错误清理和 kill -9 续传；
  当时 fmt/clippy/workspace 283 项测试通过（e2e 68 项）。真实 1 Gbps/多千兆
  吞吐与 50GE 实机性能回归待执行。详见
  [ssh-data-channel.md](ssh-data-channel.md) §9.11。
- **2027-01-02（`qsync send` 多 SSH 隧道支持实现）**：按
  [ssh-data-channel.md](ssh-data-channel.md) §10 实现。先将 `receive` 的
  承载进程/端点管理抽成 `ssh_carriers` 公共层（无行为变化），再由
  `send` 使用：收到 `Ready.tcp_port` 后为 `--data-path ssh` 或 `auto` 的
  SSH 回退启动固定最多 3 条独立 `ssh -N -L` 隧道，`--ssh-carriers` 默认
  `auto = min(3, parallel)`，数据流按 `i % N` 轮询；主控制 SSH 仍运行
  `server --stdio` 且不承担数据隧道。本地端口去重，启动 300 ms 稳定检查，
  主/额外隧道启动失败统一最多重试 3 次，额外隧道仍失败降级到已建立隧道。
  不改 `qsync-core`、控制协议 v3、帧、server、隐藏 sender 或续传语义；
  不做运行时隧道替换/重连，窗口后隧道退出由重跑按 `.part`/`.meta` 续传。
  fake SSH e2e 新增 8 项覆盖单隧道、多隧道轮询、主/额外隧道端口重试、
  额外隧道降级、参数错误、已有状态续传和 kill -9 续传；当时 fmt/clippy/
  workspace 295 项测试通过（e2e 76 项）；真实 OpenSSH 多隧道实机验证
  待执行。详见 [ssh-data-channel.md](ssh-data-channel.md) §10。

## 8. M8 计划：QUIC 数据面评估（2026-12-12 立项）

- **要回答的问题**：老内核发送端（无内核 BBR）上，用户态 QUIC 自带 BBR 能否
  把丢包 WAN 的吞吐从 CUBIC 水平救回来；新内核上 QUIC 能否平替 TCP+BBR；
  LAN 10GE 的用户态开销多大。
- **判定门槛（预注册，事后不修改）**：
  - G1：r02→r01、100 ms、0.1% 丢包、10 GiB，QUIC+BBR ≥ 40 MiB/s 且
    ≥ 4× 同条件 TCP+CUBIC → 老内核 WAN 场景有实际价值。
  - G2：r01→r02、100 ms、0.1% 丢包，QUIC+BBR ≥ TCP+BBR 的 85% → 用户态
    开销可接受。
  - G3：LAN 10GE，QUIC ≥ TCP+BBR 的 50% → 否则 LAN 永久保留 TCP，QUIC
    只作为 WAN 条件化路径。
  - G1+G2 成立则 QUIC 数据面可立项实现；G1 成立、G2 不成立则仅老内核 WAN
    条件化引入；G1 不成立则放弃并记录原因。
- **方法**：复用 M7 的 r01/r02 与 netem。原型
  `prototypes/src/bin/m8_quic.rs` 使用 quiche 0.30.1（BBRv2/gcongestion），
  单连接 × N 个双向 stream，复用 56 B 帧与 BLAKE3 校验，仅评估传输层
  （无续传/控制面）；netem 同一分带同时匹配 TCP 41000 和 UDP 4433。
- **用例与编排**：`experiments/configs/m8-quic.json`、
  `experiments/scripts/run_m8_quic.py`；S0 LAN、S1 新内核、S2 老内核、
  S3 突发丢包、S4 10 GiB 决定性 cell。
- **阶段**：M8-0 构建 spike（quiche/BoringSSL 在目标环境可运行）；M8-1 原型；
  M8-2 编排与 UDP 整形校验；M8-3 pilot 校准；M8-4 正式矩阵；M8-5 报告与
  决策记录。
- **结论（2026-12-12）**：G1 成立（老内核发送端 QUIC+BBR 65.5 MiB/s，
  8.2× CUBIC；1% 丢包与突发丢包下分别 49.8 vs 1.8、41.4 vs 1.2）；G2 不
  成立（新内核 100 ms/0.1% 丢包：QUIC 64.9 vs TCP+BBR 95.4，约 68%；
  10 GiB 下 65.8 vs 105.0，约 63%）；G3 不成立（LAN QUIC 202 vs TCP 1094，
  约 18%）。复查（最终二进制）：QUIC 64.6 vs TCP+BBR 96.7（67%），与矩阵
  一致；无丢包时 94.4 vs 97.2 基本持平，说明用户态开销本身不是 1 Gbps
  下的上限，差距来自 quiche BBRv2 的稳态丢包响应（启动丢包计数诊断无
  改善）。qsync 的决策：v0.1.x 不实现 QUIC，目标平台（Rocky Linux 9+，
  内核 BBR）保持 TCP+BBR，LAN 保持 TCP；老内核 WAN 需求客观存在，QUIC
  数据面集成单独立项（见 §9），不随 v0.1.x 发布。证据见
  [M8 报告](../experiments/reports/m8-quic.md)。

## 9. M9：QUIC 数据面集成（Q0-Q5 完成；P4 D1/D2/D3 完成）

老内核 WAN 需求客观存在（发送端无法启用内核 BBR）。M8 已证明该场景下
用户态 QUIC+BBR 相对 CUBIC 有 8～35× 的吞吐收益（0.1%/1%/突发丢包）。
M9 将其实现为 TCP 之外的条件化数据面，不替代新内核和 LAN 的 TCP+BBR。

- **状态**：2026-12-12 设计完成，Q0 栈验证通过；Q1 数据面抽象、Q2
  显式 QUIC、Q3 `auto`、Q4 产品路径矩阵与 v0.2.0 发布完成
  （2026-12-13）。Q0-Q5 完成；v0.2.0 已发布；P4 多连接 D1 原型完成
  （2026-12-13）：10GE LAN N=8 为 3.7–3.9×，老内核 1 Gbps CPU 余量
  通过，10G WAN N=16 约 447.7 MiB/s；N=32 无增益，BBRv2 单连接未更快。
  D2 产品集成完成（2026-12-14）：10GE LAN N=8 在新内核接收端为
  921.6 MiB/s（10 GiB 1069.6–1079.9），老内核 3.10 接收端为 500.7
  （inflight 4 为 568.8）；老内核 1 Gbps N=4 103.0 MiB/s 且单连接
  线程约 16%；协议 v3，默认仍 1 连接。D3 发布验证完成（2026-12-14）：
  D-G1 通过；D-G2 1 GiB 通过、10 GiB N=4 94.9% 边界；10GE LAN
  新内核 10 GiB N=8 1076.0，老内核 3.10 519–537（inflight 4 588）；
  老内核 1 Gbps 10 GiB 推荐 N=2。默认和 `auto` 不变。v0.3.0 于
  2026-12-14 发布。
- **设计文档**：[quic-data-plane.md](quic-data-plane.md)。
- **Q0 结果**：quinn 0.11.12 静态 musl 在 3.10 运行；老内核 10 GiB、
  100 ms/0.1% 下 QUIC+BBR 106.3 MiB/s vs TCP+CUBIC 7.5（14.18×）；
  新内核 10 GiB 下 87.5 vs TCP+BBR 105.9（82.6%，1 GiB 筛选 86.2%），
  未达 Q-G2 的 85%，但不阻塞 M9；发送端 CPU 95%、RSS 46 MiB。见
  [Q0 报告](../experiments/reports/m9-q0.md)。
- **Q4 结果**：10GE LAN 产品 QUIC 64.5 MiB/s vs TCP 1105.4（两端
  `auto` 选 TCP）；10 GiB 新内核 QUIC 56.6 vs TCP+BBR 105.2（53.8%，
  Q-G2 未达 85%，非阻塞），老内核 QUIC 53.4 vs TCP+CUBIC 7.2（7.4×，
  Q-G1 通过）；老内核 1% 丢包 QUIC 51.0 vs TCP 1.7，突发丢包 QUIC
  47.7 vs TCP 1.2。
  容器 NAT/UDP 回退、loopback SHA/续传和 20 次 stress 通过；Q-G6 在
  满 1 Gbps 下仍为风险。v0.2.0 随后于 2026-12-13 发布。见
  [Q4 报告](../experiments/reports/m9-q4.md)。
- **Q5/P1 结果**：checkpoint 默认改为 16 MiB/100 ms 后，Q-G1 10 GiB
  108.6 vs TCP+CUBIC 7.9（13.7×）；Q-G2 默认 82.2%。P1 采用 QUIC
  专属默认 8 MiB chunk/inflight1 后，默认值复验 10 GiB QUIC 101.2 vs
  TCP+BBR 110.3（91.8%，Q-G2 通过），LAN 205.7，老内核 WAN 95.0
  且正确选 QUIC、CPU 89–92%。T1（UDP 缓冲 64 MiB）和 T2（零拷贝写
  路径）后，10 GiB QUIC 交替 103.3 vs 110.0（93.9%），LAN 227.3，
  缺页 -93%。TCP 默认不变。见 [Q5 报告](../experiments/reports/m9-q5.md)。
- **已定方案**：
  - server：`--transport tcp|quic|both`；client：`--protocol tcp|quic|auto`。
  - `auto` 在启动 server 前探测本机 BBR：可用走 TCP+BBR；不可用启动
    `both`，再做一次 QUIC 握手，RTT ≥ 10 ms 或握手丢包选 QUIC，否则 TCP；
    握手超时回退 TCP，证书错误不回退。
  - 控制协议 v2 先报告 `tcp_port` 和 `quic{port,cert_hash}`；D2 起升到
    v3，`quic` 改为 `{ports, cert_hash, connections}`，不做旧/新兼容。
  - 默认一条 QUIC 连接 × N 条双向 stream；D2 起显式
    `--quic-connections M` 使用 M 条独立连接，stream 总数仍为
    `--parallel`，整 chunk 绑定；56 B 帧、AUTH、ACK_COMMIT、checkpoint
    不变。默认 1 连接，见设计文档 §13。
  - 临时自签证书 + 经 SSH 下发的 BLAKE3 指纹 pin；ALPN `qsync/1`。
  - 技术栈：quinn 0.11（BBRv1）+ rustls/ring + rcgen；Q0 硬门槛验证。
- **阶段**：Q0 完成 → Q1 数据面抽象完成 → Q2 显式 QUIC 完成 → Q3
  `auto` 策略完成 → Q4 产品路径矩阵完成 → v0.2.0 已发布（2026-12-13）
  → P4 D1 原型完成（2026-12-13）→ D2 产品集成完成（2026-12-14）
  → D3 发布验证完成（2026-12-14）→ v0.3.0 已发布（2026-12-14）。
- **验收**：Q-G1～Q-G6，见设计文档 §10。Q-G1 为硬门槛；Q-G2 不达标不
  阻塞发布，因为新内核仍选 TCP。D3 发布门槛见设计文档 §13.9：D-G1
  通过，D-G2 1 GiB 通过、10 GiB N=4 为 94.9% 边界。
- **证据**：[M8 报告](../experiments/reports/m8-quic.md)、
  [Q0 报告](../experiments/reports/m9-q0.md)、
  [Q4 报告](../experiments/reports/m9-q4.md)、
  [Q5 报告](../experiments/reports/m9-q5.md)、
  [D1 报告](../experiments/reports/m9-multi.md)、
  [D2 报告](../experiments/reports/m9-d2.md)、
  [D3 报告](../experiments/reports/m9-d3.md)、
  [W1-0 报告](../experiments/reports/m9-w1.md)。
- **后续专项**：Q5/P1 已处理 per-chunk ACK/checkpoint 和 16 MiB chunk
  vs 8 MiB stream window：checkpoint 改 16 MiB/100 ms，QUIC 默认改
  8 MiB chunk/inflight1，10 GiB 默认复验 101.2 vs TCP+BBR 110.3（91.8%）；
  T1/T2 后为 103.3 vs 110.0（93.9%）。
  剩余方向为单连接/单 flow RSS、逐包 TLS/GSO/MTU、BBR pacing、
  `worker_threads` 和 25GE+ 多连接；详见
  [quic-data-plane.md](quic-data-plane.md) §12.2。
  P4 多连接 D1 原型完成（2026-12-13，§13）：10GE LAN N=8 635–664 MiB/s
  （3.7–3.9×）；老内核 1 Gbps N=2–4 保持 link rate、单核 CPU 降到
  33–62%；10G WAN N=8 338.5、N=16 中位数 447.7 MiB/s，N=32 447.2
  且 server 22 核，4–6 Gbps 目标未达；BBRv2 单连接 65.4/71.0 也未
  快于 quinn 的 96.3。D2 优先 10GE LAN/1 Gbps 老内核；10G WAN 继续
  GSO/GRO/卸载和栈效率评估，不把 BBRv2 当作单独解。见
  [m9-multi.md](../experiments/reports/m9-multi.md)。P6 BBRv2/库选型
  见 §12.5，暂不换 quinn。
  D2 产品路径（2026-12-14）：10GE LAN 老内核接收端 N=1/2/4/8 为
  186.5/343.7/474.4/500.7 MiB/s，N=8 + inflight4 为 568.8；新内核
  接收端 N=1/2/4/8 为 227.1/380.1/657.1/921.6，10 GiB N=8 为
  1069.6–1079.9（抽验 SHA 通过），达到 700–1100 目标。老内核 1 Gbps
  N=1/2/4 为 100.2/100.4/103.0，N=4 单连接线程约 15–17.5%。
  老内核 3.10 接收端是 LAN N=8 的 UDP 栈上限；新内核接收端不构成
  瓶颈。见 [m9-d2.md](../experiments/reports/m9-d2.md)。
  D3 发布验证（2026-12-14）：10GE LAN 正向 1 GiB N=1/2/4/8 为
  212.0/332.9/463.9/519.0，10 GiB N=8 536.9；反向 10 GiB N=8
  1076.0；老内核 1 Gbps 1 GiB N=4 101.0、10 GiB N=4 104.2（94.9%
  边界）。kill -9、TCP↔QUIC 和 N↔1 续传全部 SHA 通过。见
  [m9-d3.md](../experiments/reports/m9-d3.md)。
- **后续工作**：v0.3.0 后的统一优先级、启动条件和暂缓项见 §10；
  P5 不阻塞 P6。

## 10. v0.3.0 之后的后续工作与优先级

v0.3.0 已发布，默认 `--quic-connections 1` 和 `--protocol auto` 不变；
10G WAN 不在 v0.3.0 产品承诺内。v0.9.0 已于 2026-12-25 发布，汇总常驻
server（TCP/QUIC）、SSH/SOCKS5 数据通道、显式高 BDP 调优、
`--write-mode direct`、接收端提交流水线和 bond 流均衡；默认值仍保持
`--protocol auto`、`--write-mode buffered` 和未设置 `--tcp-socket-buffer`
时 OS 自动调优。后续工作按证据和门槛启动，不凭感觉改默认值。

### 10.1 当前判断

- **10GE LAN**：TCP+BBR 约 1121 MiB/s，接近线速；显式 QUIC 在新内核
  接收端 N=8 为 1076 MiB/s（约 TCP 的 96%），老内核 3.10 接收端
  N=8 为 519–537 MiB/s（inflight 4 为 588）。剩余差距主要在单连接
  用户态 QUIC、接收端 UDP 栈和连接并行度；明文 TCP 与 TLS 1.3 QUIC
  不是同安全等级，加密是成本之一，但不能单独解释全部差距。
- **1 Gbps WAN**：QUIC N=1/2 约 109–110 MiB/s，与 TCP+BBR 的
  105–110 MiB/s 基本持平；老内核发送端相对 CUBIC 约 14×。该场景已
  达到 v0.3.0 目标。
- **10G WAN**：W1-0 已完成（2026-12-14）：v0.3.0 产品 10 GiB 在
  10 Gbps netem/100 ms/0.1% 下 QUIC N=1/4/8/16 中位数 141.2/202.6/
  195.6/325.3 MiB/s，N=16 约 2.7 Gbps，低于 D1 原型参考 447.7；
  同条件 TCP+BBR（parallel 8，8 连接）为 188.4（发送端 CPU 16%、
  接收端 69%）。
  N=16 接收端锁/Futex 约 38.2%、UDP rcvbuf 错误约 1.06–1.18M，
  AEAD+BLAKE3 约 7.6%；发送端 GSO 已生效（约 9.5 包/次 sendmsg），
  接收端 3.10 不支持 UDP GRO。W1-1 完成（2026-12-15）：UDP 缓冲
  256 MiB 消除 rcvbuf 错误但 N=16 仅 362.6 MiB/s；锁/Futex 主因是
  musl malloc/free 锁竞争，mimalloc/jemalloc 将 N=16 提升至
  367–375 MiB/s（+5–7%），仍低于 W1-2 门槛 447.7 MiB/s；通用回归
  中 10G WAN N=8 回退约 8–10%，10GE LAN 正向 QUIC 提升 41–82%，
  TCP/1 Gbps WAN 无吞吐收益且 CPU/RSS 上升。按门槛停止分配器替换
  方向；P6（W2）主 A/B 完成（2026-12-15）也未见替代库收益：
  统一原型 harness 在 10G WAN 10 GiB N=1/4/8 下 quinn BBRv1 中位数
  122.1/281.8/343.0 MiB/s，noq BBRv3 回退 20.9–28.9%，s2n BBRv2
  回退 19.8–30.6% 且 N=8 0/3 成功；P6 停止，继续 quinn。10G WAN
  仍是探索性专项，不承诺 10G 线速。
- **高带宽 10GE 基线（2026-12-16）**：10 GiB 非周期随机 tmpfs 数据、
  v0.3.0 发布二进制默认一次性 `server --stdio` 路径（不是常驻 server）。
  10GE LAN TCP+BBR/`auto` 正向 1121.1/1121.3、反向 1115.1/1114.9
  MiB/s（iperf3 1122–1128），QUIC N=1 正向 216.5、反向 229.0；
  10G WAN 正向 6 条件（100/200 ms × 0.01/0.1/1%，netem 10gbit）
  TCP 为 203.4/188.2/128.4/97.4/86.0/56.6 MiB/s，QUIC N=1 为
  169.0/141.6/110.1/97.7/80.0/62.9；`auto` 在新内核发送端全部选
  TCP+BBR。72 次正式测量全部 SHA-256 通过、UDP 错误 0；未改代码或
  默认值。WAN 反向/老内核 CUBIC 和 10GE 扩展扫描后由 2026-12-25/26
  v0.9.0 混合内核补全矩阵完成（158 measured + 50 warmup 全部通过），
  200GE 待执行；50GE LAN 于 2026-12-18 完成，见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md)。详见
  [10GE 报告](../experiments/reports/m9-hb-10ge.md)。
- **常驻 server 10GE 对照（2026-12-16）**：常驻端 HEAD `9de8845`
  静态 musl，一次性参照 v0.3.0；按接收端/固定 transport 分组
  `--start`/`--stop` 并串行复用，完成 LAN 双向 + WAN 正向 6 条件，
  72/72 正式测量 `rc=0`、size/SHA 通过；24 组中位数变化中位数
  -0.06%（范围 -5.56% 到 +1.48%），无系统性吞吐差异；完整队列约
  3 小时 02 分，与一次性两阶段活动耗时几乎相同。两臂二进制版本不同，
  严格同二进制配对 A/B 未做。详见
  [常驻 server 对照报告](../experiments/reports/m9-hb-10ge-persistent.md)。
- **高带宽 50GE 基线（2026-12-18）**：HEAD `5cd8678` 静态 musl、
  32 GiB 非周期随机 tmpfs，常驻单 server `--transport both` 串行复用；
  烟测 9/9、probe 12/12、正式 39/39 全部 `rc=0`、size/SHA 通过。
  LAN 正向 TCP/`auto` 中位数 3678.5/3213.7 MiB/s，反向 TCP 2182.6；
  QUIC N=1 正向 494.1，扩展扫描 N=1/4/8/16 为
  505.1/1695.4/2098.8/1916.1 MiB/s。4 个 pinned iperf3 进程链路
  基线 5616.7 MiB/s（约 47.1 Gbps），qsync 未用满 50GE；正向受
  LACP slave 偏斜、单连接约 1 GiB/s 和接收端扩展限制。接收端诊断与
  netem v3（2026-12-21）在源端口均衡流 + UDP GRO 下取得无 netem
  47.0Gbps（约 48.4Gbps wire）、0–0.002% 丢包基线；txdiag 将发送侧
  突发丢包定位为 A bond slave 叶子 `fq_codel` CoDel AQM（bigfq 无效，
  aqmoff/pfifo 叶子可消除），剩余 netem 0.01% GSO 46 分段粒度丢包和
  B `rx_discards_phy`（0.014–0.019%，baseline 0.037–0.076%），50GE WAN
  正式矩阵暂不启动；未改产品代码或默认值。2026-12-24 完成 WAN 6 条件
  仿真基线（`pfifo` leaf、ring 1024、预热；0.01%/0.1%/1% 条件下总丢包
  约为注入 + B PHY 底噪，GSO 46 分段粒度已量化）；qsync 产品路径
  1 GiB/32 GiB 烟测通过（32 GiB `auto` 选 TCP+BBR，205.7 MiB/s），
  正式矩阵已启动并按计划中止（保留 20 行 measured partial raw，转入单轮
  优化探索）；2026-12-24 完成 16 小时后台矩阵（默认 WAN 6 条件正式矩阵、
  调优 TCP/QUIC 6 条件矩阵、LAN 全量回归，共 183 measured + 61 warmup
  全部通过；调优 TCP 884.7–2643.9 MiB/s、QUIC 578.4–1358.7 MiB/s，
  默认值/auto 未改）。2026-12-25 完成最小验证：P1/P1B LAN 回归 A/B
  未复现 QUIC N8/N16 降幅（无代码回归），P2 QUIC 流控窗口放大到
  64/128 MiB 无吞吐收益，冻结 QUIC 调参；显式高 BDP 调优用法已写入
  用户指南，默认不变。C2 `O_DIRECT` 写路径已产品化为 `--write-mode
  buffered|direct`（默认 buffered，C1 原型移除）。2026-12-25 50GE
  最小回归 5/5 measured 通过：WAN 调优 TCP/QUIC 与 16h 基线一致，
  tmpfs direct 回退日志与告警通过；独立 NVMe commit 流水线 A/B 显示
  buffered 模式 XFS +35.3%、ext4 +12.6%，direct 无显著差异
  （0.0%/+0.7%），保留当前流水线。10GE 扩展/反向/老内核补全矩阵已于
  2026-12-25/26 完成（158 measured + 50 warmup 全部通过）；剩余待补为
  50GE WAN 反向/老内核 CUBIC、50GE NVMe 存储到存储和 200GE（受环境
  限制），详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md) §7.10–§7.20 和
  [10GE 报告](../experiments/reports/m9-hb-10ge.md) §10。
- **测量口径**：W1-0 已补 v0.3.0 产品基线、TCP+BBR 对照和 perf 分解；
  后续仍需区分 AEAD/加密、系统调用/包率、拷贝/调度和内核 UDP 栈，
  必要时补 TCP+TLS/kTLS 或隧道对照。现有“明文 TCP 1121”只代表可信
  局域网。

### 10.2 工作包与筛选结论

| 工作包 | 内容 | 启动条件 | 建议门槛/停止条件 | 状态 |
|---|---|---|---|---|
| **W1** | GSO/GRO/10G WAN 栈效率专项 | 立即启动，但只做 profiling | 先补 v0.3.0 产品路径和 TCP+BBR 10G WAN 基线；按 profiling 选择 GSO/GRO、批量收发、加密/校验卸载、拷贝/调度优化或转 P6；原型在 10G WAN 10 GiB N=16（产品上限；原型 N=32 仅参考）相对 W1-0 产品基线提升 ≥10–15%、且不低于 D1 参考 447.7 MiB/s，10GE LAN/1 Gbps WAN 无回退才考虑产品化；探索目标 4–6 Gbps | W1-0 完成（2026-12-14）；W1-1 完成（2026-12-15），W1-2 未达标，分配器替换方向停止 |
| **W2（P6）** | 拥塞控制与 QUIC 库选型独立 A/B | W1 profiling 显示 CC/pacing/丢包响应是主因，或 GSO/GRO 收益不足 | quinn BBRv1 vs quiche BBR2/s2n BBRv2/noq BBRv3 等受控 A/B；目标路径 >10–15% 才考虑换库；必须保住静态 musl、单文件和控制协议；不改默认 | 主 A/B 完成（2026-12-15）：10G WAN N=1/4/8 中 noq/s2n 均慢于 quinn 且 s2n N=8 失败，主门槛未通过；停止 P6，继续 quinn |
| **W3（P5）** | 两级 ACK/批量提交 | 100G 目标明确，或高带宽测量证明 checkpoint/ACK 成为瓶颈 | 100G 约 12.5 GB/s、100 ms BDP 约 1.25 GB；需改协议和恢复语义；当前不设计、不实现 | 挂起 |
| P2/P3 | stream/connection window；`worker_threads`/批量 `block_on` | 仅当 W1 profiling 指向窗口或适配器 | 不单独启动；有明确收益再 A/B | W1-1 显示阻塞适配器 `block_on` 和 commit/state 锁不是主因；不启动 |
| 25GE+ 多连接 | 更高带宽 LAN 的连接数扩展 | 有明确目标环境 | 不先于 W1；不作为当前承诺 | 观察 |
| 产品缺口 | IPv6 跨机路径、`--verify`、无 SSH 接收、fail-fast 部分存活等 | 由独立需求触发 | 不纳入本轮性能计划 | 不选 |

**当前确认的下一步**：W1-0、W1-1 和 P6（W2）均已完成并记录负结果
（报告见 [W1-1 报告](../experiments/reports/m9-w1-1.md)、
[P6 报告](../experiments/reports/m9-w2-p6.md)）。W1-1 停止分配器替换
方向；P6 主 A/B 在 10G WAN 10 GiB N=1/4/8 下 noq/s2n 均低于同轮
quinn baseline（noq 回退约 21–29%，s2n 回退约 20–31% 且 N=8 失败），
主门槛未通过，按停止条件停止 P6。继续使用 quinn，不改产品代码、
默认连接数或 `auto`；不启动 GSO/GRO 产品化、P6 后续或 P5 设计。

### 10.3 W1 的 profiling 与门槛

- **W1-0 基线**：用 v0.3.0 产品二进制在 10 Gbps netem、100 ms、0.1%
  丢包、10 GiB 下测 N=1/4/8/16（产品上限 16；N=32 仅原型参考），并补
  同条件 TCP+BBR 对照。D1 原型没有 checkpoint/ACK，不能替代产品基线；
  现有 10G WAN 接收端为老内核、缺少 UDP GRO，不能代表新内核接收端。
- **W1-0 指标**：吞吐、进程/线程 CPU、核数、包率、`sendmsg`/`recvmsg`
  系统调用率、`perf` 分解（quinn、AEAD/ring、memcpy、futex/调度、
  内核软中断）、UDP 丢包/接收缓冲错误、GSO/GRO/MTU 状态；必要时补
  TCP+TLS/kTLS 或隧道对照，用于判断加密成本。
- **能力检查**：确认内核 UDP GSO/GRO 支持（老内核 3.10 不支持）以及
  quinn/quinn-udp 是否启用 GSO/GRO/批量收发；验证环境需确认两端内核均
  支持对应 offload，不能把一端能力外推到两端。
- **W1-0 结果（2026-12-14）**：见
  [W1-0 报告](../experiments/reports/m9-w1.md)。10G WAN 10 GiB 下
  v0.3.0 QUIC N=1/4/8/16 中位数 141.2/202.6/195.6/325.3 MiB/s，
  TCP+BBR（parallel 8，8 连接）188.4；N=16 接收端 CPU 534.6%、锁/Futex 约 38.2%、
  UDP rcvbuf 错误约 1.06–1.18M、AEAD+BLAKE3 约 7.6%；发送端 GSO 已
  生效（约 9.5 包/次 sendmsg），接收端 3.10 无 UDP GRO；反向 N=16
  312.2（265.5–359.0），老内核发送端无 GSO 且 qdisc/netem/CPU 开销高。
- **W1-1 原型**：只有 profiling 指向包率/系统调用、加密/校验或拷贝/
  调度问题时，才做对应原型；若指向 CC/pacing/丢包响应，转入 W2。
  W1-0 指向接收端阻塞适配器/Futex 与接收缓冲，建议优先做该方向的
  A/B；发送端 GSO 已生效、接收端 GRO 受老内核限制，暂不先做 GSO/GRO
  产品代码。原型不改默认，不进入发布构建，先做 A/B。
- **W1-1 结果（2026-12-15）**：见
  [W1-1 报告](../experiments/reports/m9-w1-1.md)。UDP 缓冲 64→256 MiB
  使 N=16 rcvbuf 错误归零但吞吐仅 339.2→362.6 MiB/s；profiling 与
  计数器将接收端锁/Futex 主因定位到 musl malloc/free 锁竞争，阻塞
  适配器 `block_on` 与 commit/state 锁次数不足以解释。mimalloc/
  jemalloc 主 A/B 将 N=16 提升至 367–375 MiB/s（+5–7%），仍低于
  W1-2 门槛 447.7 MiB/s；通用回归中 10G WAN N=8 回退 7.8–9.6%，
  10GE LAN 正向 QUIC 提升 41–82%，TCP/1 Gbps WAN 无吞吐收益且
  CPU/RSS 上升。W1-2 未达标，停止分配器替换方向；未改产品代码/
  默认值，未启动 P6/P5。
- **W1-2 门槛**：10G WAN 10 GiB N=16（产品上限；原型 N=32 仅参考）
  相对 W1-0 产品基线提升 ≥10–15%，且不低于 D1 参考 447.7 MiB/s；
  10GE LAN 和 1 Gbps WAN 无回退，SHA/正确性通过；达标才评估产品化，
  未达标则停止该方向并记录，不继续加连接或改默认值。探索目标 4–6 Gbps；
  10G 线速和 100G 不在本专项。

### 10.4 P6 与 P5 的边界

- **P6**：不依赖 P5。只做目标路径的受控 A/B，先固定 offload、缓冲、
  连接数和测试环境；换库必须保住静态 musl、单文件和控制协议；无
  >10–15% 收益则继续 quinn。P6 主 A/B 已完成（2026-12-15）：10G WAN
  10 GiB N=1/4/8 下 quinn 0.11.12 BBRv1 中位数 122.1/281.8/343.0
  MiB/s，noq 1.7.0 BBRv3 为 96.6/201.7/243.8（回退约 21–29%），
  s2n-quic 1.93.0 BBRv2 为 98.0/195.5 / N=8 0/3 成功（回退约
  20–31%，N=8 超时失败）；s2n 旧内核发送端另有 UDP GSO 不兼容。
  主门槛未通过，按停止条件停止 P6，未运行回归矩阵，继续 quinn，
  不改默认值或产品库，不启动 P5。详见
  [P6 报告](../experiments/reports/m9-w2-p6.md)。
- **P5**：只面向 100G 目标。100G 下每 chunk 的 `fdatasync` + meta +
  `ACK_COMMIT` 无法匹配 12.5 GB/s；需要把“收到”和“持久化”拆成两级
  ACK，并批量提交多个 chunk，同时保证崩溃一致性和续传语义。100G
  目标未明确前不启动，也不阻塞 W1/P6。

### 10.5 当前暂不启动的环境专项（2026-12-22）

- **原则**：优先通用工具功能、正确性和跨环境收益；面向具体 50GE/LAG/
  NVMe 实验环境的优化与实验暂不启动，避免把环境特定参数或实现默认化。
- **暂不启动**：
  1. 优化后的 50GE 完整 LAN 复测矩阵及 50GE WAN 正式矩阵已由
     2026-12-24 16 小时矩阵完成（默认/调优 WAN 正式矩阵和 LAN 全量回归，
     见 50GE 报告 §7.17），2026-12-25 最小验证完成 LAN 回归 A/B 归因、
     QUIC 流控窗口原型、C2 产品化、50GE 最小回归和 commit 流水线真实
     磁盘 A/B（见报告 §7.18–§7.20），不再列为暂不启动项；10GE 补全
     矩阵已于 2026-12-25/26 完成（158 measured + 50 warmup 全部通过）；
  2. NVMe 存储到存储矩阵、环境专项写路径/checkpoint 调参；常规磁盘
     `pwrite` 路径的正确性、续传、提交不变量和独立 NVMe 单机最小验证
     已于 2026-12-22 完成（50GE 报告 §7.6），不再重复启动该最小验证；
  3. bond/LAG 策略扩展验证、交换机 LAG 核对及多应用/多常驻 server
     并发实验；现有 `flow_balance` 只保留最小安全回退验证（2026-12-22
     已补单测），不扩展并发 server 会话功能；
  4. tmpfs/ramfs mmap 写路径门控与进一步优化；mmap 写路径已移除，
     产品统一使用 `pwrite`。
- **通用瓶颈提取（2026-12-22）**：已有 50GE raw 的只读汇总见 50GE 报告
  §7.5；通用候选为接收端同 inode 并发写争用、真实存储上的
  commit/`fdatasync` 串行成本、QUIC 用户态与多连接接收缓冲。独立 NVMe
  单机最小验证（2026-12-22，报告 §7.6）已确认同 inode `pwrite` 争用在
  NVMe/XFS 上复现，并验证续传/提交不变量；单文件 `pwrite` 在 NVMe/XFS
  上约 2.2 GiB/s 平台（T1 已约 2.25 GiB/s），仅靠增减同 inode 并发度
  未必突破；后续若优化写路径，需评估写合并、分片暂存后合并等方案和额外
  拷贝成本，并保持 ACK 前持久化顺序与内存有界。减少同 inode 并发写/
  合并写作为后续通用候选：C1 单写者/写合并原型 2026-12-23 在 50GE
  tmpfs 完成 32 GiB A/B，回退 38.7%–46.7%，判定不进入默认路径，原型
  已于 2026-12-25 移除。C2 同 inode 对齐 `O_DIRECT` 在 2026-12-23
  完成验证：NVMe/XFS P4/P8/P16 提升 276.7%–291.5%，NVMe/ext4 提升
  174.1%–198.1%，P1 基本不变，XFS/ext4 `kill -9` 续传/SHA 通过；
  50GE tmpfs 自动回退 C0 且与 buffered 无可见退化（50GE 报告 §7.9）。
  2026-12-25 C2 已产品化为显式 `--write-mode buffered|direct`（默认
  仍 buffered），`QSYNC_WRITE_MODE` 原型开关已移除，协议/meta/默认值
  不变；慢盘/网络文件系统未自动探测，属显式可选调优。C3 不启动。
  2026-12-25 commit 流水线真实磁盘 A/B 显示 buffered 模式 XFS +35.3%、
  ext4 +12.6%，direct 无显著差异（0.0%/+0.7%），保留当前流水线。
  候选设计与验证结果见
  [write-path-optimization.md](write-path-optimization.md)。上述环境
  专项仍暂不启动。
- **启动条件**：50GE 实验环境或 NVMe 硬件重新可用且有明确实验需求，
  或通用 profiling 证明某项改动具有跨环境收益；不提前实现或维护实验
  脚本，不基于单一环境单次测量修改默认值。
