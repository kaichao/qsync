# AGENTS.md

本文件是 qsync 仓库的根级编码代理规范，适用于 Claude Code、Codex 及其他编码工具。
根目录只保留这一份 AGENTS.md；除非未来某个子树出现明显不同的规则，不要新增子
AGENTS.md。`CLAUDE.md` 只负责把本文件导入 Claude Code。

## 1. 先读文档

按顺序阅读：

1. `README.md`：当前状态、安装和可运行命令。
2. `docs/README.md`：文档索引、当前发布状态和阶段状态。
3. `docs/user-guide.md`：用户安装、容器部署、传输、续传和故障排查。
4. `docs/roadmap.md`：当前缺口、部署边界、实验历史和功能取舍。
5. `docs/v0.1-implementation-spec.md`：协议、CLI、meta/checkpoint 和验收标准。
6. `docs/quic-data-plane.md`：QUIC 数据面的设计、协议和实施方案。
7. `docs/ssh-data-channel.md`：SSH 数据通道、`qsync receive` 设计及实现记录。
8. `docs/receive-data-path-optimization.md`：接收端直连/QUIC/多承载优化设计。
9. `docs/checkpoint-meta-optimization.md`：meta v2 增量持久化设计。
10. `docs/bandwidth-limit.md`：发送端带宽限制设计与边界。
11. `docs/project-layout.md`：目录边界和多阶段原型规则。
12. `experiments/reports/`：各阶段实验证据和结论；关键报告包括
    `m4-ssh-integration.md`、`m5-baseline.md`、`m5-physical.md`、
    `m5-nat.md`、`m3-resume.md`、`m9-q0.md`、`m9-hb-10ge.md`、
    `m9-hb-50ge.md`。

## 2. 项目目标与边界

qsync 是单文件、高吞吐、可断点续传的点对点传输工具，目标文件为 10 GB 以上。
M1～M6 已完成；历史实验、验收结果和未完成矩阵见 `docs/roadmap.md` 和
`experiments/reports/`，本文只保留当前约束和重要状态。

主要运行形式是容器内的 qsync 进程。计算框架的 node-agent 属于外部组件：
qsync 不实现 node-agent，也不要求它理解 qsync 控制消息。qsync 只要求 receiver
的 SSH 端点能执行 `qsync server --stdio`，并放行数据端口段；仅 SSH 可达时
还需允许 TCP 端口转发（`AllowTcpForwarding`）；使用外部 SOCKS5 代理时，
代理需能访问接收端数据端口并允许 TCP `CONNECT`。SSH pull 型 `qsync receive`
则要求源端 sshd 允许 remote TCP forwarding，且源端安装包含隐藏
`sender --stdio` 的同版本 qsync。

必须保持的边界：

- 只传单个普通文件；不做目录、多文件、递归同步、压缩、去重或增量差异。
- 默认 `--protocol auto`；数据监听为 IPv4/IPv6 双栈。发送端能用 BBR 时走
  TCP+BBR；不能时启动 TCP/QUIC 双数据面并探测，QUIC 握手 RTT ≥ 10 ms 或
  握手丢包选 QUIC，否则 TCP。也可用 `--protocol tcp` 或 `--protocol quic`
  显式覆盖。QUIC 仅用于无法启用内核 BBR 的 WAN 发送端，见
  `docs/quic-data-plane.md`。
- WAN 优先要求发送端内核 >= 4.9 并启用 BBR；CentOS 7（3.10）无 BBR，由
  `auto` 选 QUIC，不作为默认 TCP WAN 目标平台，目标内核和真实 WAN 路径仍需
  复核。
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
  控制协议、帧格式和恢复语义不变。`qsync send` 固定最多 3 条 `ssh -N -L`
  多隧道：`--ssh-carriers auto|1|2|3`（默认 `auto = min(3, parallel)`，显式
  N 须 `N <= parallel`，仅 ssh/auto 回退生效，direct/socks5 不建隧道），收到
  `Ready.tcp_port` 后启动 N 条独立隧道，`parallel` 条流按 `i % N` 轮询；
  主/额外隧道启动失败最多重试 3 次并更换本地端口，额外隧道仍失败降级；
  窗口后或传输中隧道退出不做运行时替换/重连，重跑按 `.part`/`.meta` 续传。
  共享 `crates/qsync/src/ssh_carriers.rs` 承载进程/端点管理。
- SSH pull 反向模式 `qsync receive`：接收端主动 SSH 到源端执行隐藏
  `qsync sender --stdio`，控制仍走 SSH stdio，数据走独立帧；默认
  `--data-path ssh` 经同一 SSH 的 `-R 127.0.0.1:R:127.0.0.1:L` 反向转发
  TCP；显式 `--data-path direct|auto` 支持源端直连接收端 TCP/QUIC（auto
  零直连成功回退 SSH，QUIC 不走隧道），复用 send 的 `flow_balance`/BBR/
  socket buffer/QUIC 多连接能力，默认仍保持 loopback+SSH 加密语义；不把
  数据混入控制 stdio，不新增协议版本或常驻 receive。固定最多 3 条反向 SSH
  多承载：`--ssh-carriers auto|1|2|3`（默认 `auto = min(3, parallel)`，主
  SSH 承载控制和承载 1、额外 `ssh -N -R` 承载 2/3），隐藏 sender 接收重复
  `--connect` 并按 `i % N` 轮询 `parallel` 条流；额外承载失败降级，不做
  运行时增益扩容/弹性加流。
- 可选发送端带宽限制 `--bw-limit SIZE`：在 `qsync-core` 发送数据面用跨
  连接/stream 共享的节拍器按 CHUNK_DATA payload 字节限速，统一覆盖
  TCP/QUIC/直连/SSH 隧道/SOCKS5/`auto`/常驻 send；`receive` 把它转发给远端
  `sender --stdio`。`server` 不接受该参数，不提供接收端强制限速，SSH 控制
  通道不限速；不改变协议、帧格式、`.meta` 和续传语义；未设置时不引入热路径
  开销。详见 `docs/bandwidth-limit.md`。
- checkpoint/meta v2：`.meta` 单文件 = v2 快照（`version=2`、bitmap、
  hashes、快照 BLAKE3）+ append-only `QSNJ` 增量日志（`seq` 严格递增、
  每记录 `64 + 40N` 字节、带记录校验）；常规提交只追加日志并 `sync_all`，
  超过 `max(1 MiB, snapshot_len/2)` 时原子压缩为 v2 快照；尾部未完成/校验
  失败记录且后续无有效记录时截断恢复，中间损坏或 checksum 有效但违反版本/
  序号/内容约束时报错；`prepare` 兼容读取并迁移进行中的 v1 meta，旧版本
  拒绝 v2（降级续传需 `--overwrite`）；`idle_workers` 提交增加 5 ms 连续
  空闲宽限期。不改变控制协议、帧格式、CLI 参数/默认值、`.part`/`.meta`
  路径和 `fdatasync(.part) → meta 持久化 → ACK` 顺序；常规提交不得克隆/
  编码完整 `TransferMeta`。详见 `docs/checkpoint-meta-optimization.md`。
- 生产代码只有 `crates/qsync-core`（数据平面库）和 `crates/qsync`
  （CLI/SSH/server）。
- `qsync-core` 不得依赖 `clap`、SSH、进程管理或 CLI 逻辑。
- `prototypes/` 和 `experiments/` 不进入发布构建。
- 不新增插件框架、传输工厂、协议注册表或无明确复用需求的 crate。

## 3. 当前阶段

已完成：

- M1～M4：多 TCP 基线、56 B 帧/BLAKE3/chunk/ACK、`.part`/`.meta` 续传、
  SSH JSON 控制协议与真实 `qsync` 二进制。
- M5：Docker 真实 sshd 容器基线、物理 10GE 基线、NAT/防火墙验证、真实
  SSH kill -9 续传和 ACK 丢失/最终 rename 故障自动化；结论见对应报告。
- M6：`v0.1.0` 发布闭环；`v0.1.1` 增加最小进度行和 IPv4/IPv6 双栈监听。
- M9 QUIC 数据面：Q0～Q5、D1～D3 和 W1/P6 完成，`v0.2.0`/`v0.3.0` 发布。
  控制协议为 v3，`--quic-connections 1..=16` 默认 1，QUIC 默认 chunk
  8 MiB/inflight 1、UDP 缓冲预算默认 64 MiB；默认 `--protocol auto` 在
  LAN/新内核继续选 TCP，老内核 WAN 选 QUIC。Q-G1 通过、Q-G2 通过（新内核
  10 GiB WAN 103.3 vs TCP+BBR 110.0 MiB/s，93.9%）。W1-1 分配器替换和
  P6 竞品库 A/B 均未达门槛，继续使用 quinn，不改默认值。设计见
  `docs/quic-data-plane.md`，历史实验见 `experiments/reports/`。
- v0.9.0（2026-12-25）已发布：常驻 server（TCP/QUIC）、SSH/SOCKS5 数据
  通道、`--tcp-socket-buffer`、`--write-mode direct`、接收端提交流水线和
  bond 自适应流均衡；控制协议仍为 v3，帧格式、`.meta` 布局和续传语义
  未变，默认 `--protocol auto`、`--write-mode buffered` 和一次性 server
  路径不变。说明见 `docs/release-notes-v0.9.0.md`。
- `main` 分支在 v0.9.0 之后已完成、尚未进入发布包：checkpoint/meta v2
  （2027-01-02）、发送端 `--bw-limit`（2027-01-01）、`qsync receive` SSH
  拉取与直连/QUIC/多承载阶段 1/2（2027-01-02）、`qsync send` 多 SSH 隧道
  （2027-01-02）。控制协议仍为 v3，帧格式不变；meta v2 会把 `.meta`
  升级为 v2，旧版本 qsync 以退出码 9 拒绝。
- 当前验证：`cargo fmt --all -- --check`、`cargo clippy --workspace
  --all-targets -- -D warnings`、`cargo test --workspace`（296 项，其中
  `qsync` e2e 76 项）通过。历史实验矩阵和阶段验收摘要见
  `docs/roadmap.md`、`docs/README.md` 及对应设计文档/实验报告。

M4/M5 及后续实现已知限制：

- 数据面目前是每连接一个阻塞线程，控制面也是 std 阻塞 I/O；尚未按 spec §4
  使用 Tokio 任务。M5 容器基线没有显示阻塞线程是瓶颈；不要在没有 profiling
  的情况下重写。
- `--memory-limit` 执行 `min(user_limit, MemAvailable×20%, 1 GiB)` 预算检查，
  但不按预算动态扩缩 buffer；每连接固定 1 MiB 帧缓冲 + 64 KiB 读缓冲。
- ACK 丢失用过期 sender bitmap 模拟；真实二进制 e2e 已覆盖 rename 前和
  rename 后删 meta 前两种崩溃残局，但未在产品二进制里加入进程级 failpoint。
- 真实 SSH、真实 SSH kill -9 续传、物理 10GE 和真实跨机 10 GiB 已验证；
  NAT/防火墙已在 Linux 容器 router 上验证，2026-12-26 另在 10GE 双机用
  接收端 iptables 验证端口段阻断/放行与 `auto` 回退；物理硬件防火墙或云
  安全组仍未验证。
- 静态 musl/CentOS 7 兼容性仍使用 `SYS_renameat2` 直接 syscall；`ENOSYS` 时
  回退 `hard_link` + `unlink`（同目录、同文件系统）。不要改回
  `libc::renameat2`，否则老 glibc/musl 链接失败。
- 每 chunk 阻塞 ACK 的提交模型在容器基线上未显示为 10 GiB 瓶颈；物理网卡
  上再评估批量 ACK。
- 目标部署平台为 Rocky Linux 9+（内核 5.14+）；CentOS 7 仅作历史验证。
  WAN 场景必须启用 BBR；CUBIC 在 0.1% 丢包下吞吐低一个数量级（M7 报告）。
- IPv6 双栈只在 loopback e2e 验证；跨机 IPv6 路径和防火墙场景尚未实测。
- `--data-path ssh` 已通过 fake SSH e2e、真实 OpenSSH 容器和跨机 10GE 验证；
  2026-12-26 接收端 iptables 端口段与 `auto` 回退验证通过（物理硬件防火墙/
  云安全组未验证）。隧道只支持 TCP（`AllowTcpForwarding` 必须开启），复用
  现有 sshd 端口、不新增 SSH 服务端端口，禁用压缩，Linux 上用
  `PR_SET_PDEATHSIG` 清理异常退出的 `ssh -N`；默认 `--ssh-carriers auto`
  使用最多 3 条固定 `ssh -N -L` 多隧道（`--ssh-carriers 1` 保持单隧道；
  额外隧道失败降级，主/额外启动失败最多重试 3 次；不做运行时替换/重连），
  吞吐低于直连；不做 UDP/QUIC 隧道、stdio 复用、`--data-host` 或 NAT
  打洞。真实 OpenSSH 多隧道实机验证待执行。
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
- 高带宽测试已完成 10GE LAN 双向、WAN 正向/反向/老内核 CUBIC 补全矩阵、
  10GE 收尾验证、10GE 常驻对照、50GE LAN、50GE WAN 仿真/优化/16 小时
  矩阵；50GE NVMe 存储到存储和 200GE 受环境限制暂不启动；50GE/LAG/NVMe/
  多常驻 server 并发等环境专项暂不启动（见 `docs/roadmap.md` §10.5）。
  默认值/`auto` 保持不变。详见 `experiments/reports/m9-hb-10ge*.md`、
  `experiments/reports/m9-hb-50ge.md`。
- QUIC 产品路径：默认 8 MiB chunk/inflight 1；10GE LAN 约 227 MiB/s vs
  TCP 约 1121（`auto` 仍选 TCP）；10 GiB WAN 新内核 103.3 vs TCP+BBR
  110.0（93.9%，Q-G2 通过），老内核 110.4 vs CUBIC 7.9（14.0×）。剩余
  慢因主要是单连接约 227 MiB/s、quinn BBR/TLS 和 4+ stream 的 UDP 接收
  缓冲；老内核接收端的 UDP 栈是 LAN N=8 的上限。默认仍 1 连接，慢因
  分析见 `docs/quic-data-plane.md` §12.2，多连接结果见 §13。
- 50GE LAN 优化中曾加入的 mmap 写路径因普通磁盘回退已移除，生产写路径
  保持 `pwrite`；保留 `--write-mode direct`、commit 流水线和
  `crates/qsync/src/flow_balance.rs` 绑流均衡（`layer3+4`/未知策略按源
  端口探测均衡，`layer2+3`/`layer2` 等策略检测后回退）。50GE/V0.9.0
  详细数据和已停止方向见 `experiments/reports/m9-hb-50ge.md` §7 和
  `docs/roadmap.md`。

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
2. 真实二进制 loopback 测试（`crates/qsync/tests/e2e/`）保持通过，包括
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
