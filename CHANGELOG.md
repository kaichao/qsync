# 变更记录

本文件记录 qsync 的用户可见变更。格式参考
[Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本遵循语义化版本。

## [Unreleased]

### 新增

- 常驻 server：`qsync server --control-socket PATH` 前台监听本机 Unix
  socket（权限 0600，无新增鉴权），`--start` 后台启动、`--stop` 停止；
  `qsync send --server-socket PATH` 经 SSH `server --attach` 串行复用同一
  server 多次传输。每次会话新 token/数据端口并支持续传；并发 attach 立即
  返回 busy（退出码 4），`--stop` 取消活动会话并保留 `.part`/`.meta`。
  控制协议 v3 和一次性 `qsync server --stdio` 不变；不做并发会话或排队。
  见 `docs/persistent-server.md`。
- 常驻 server 支持 QUIC：`server --transport tcp|quic|both`（默认 tcp），
  `send --server-socket` 支持 `--protocol quic` 和 `auto`。每个 attach 会话
  独立创建证书、UDP socket、QUIC endpoint 和 runtime，会话结束完整关闭并
  释放端口；`auto` 在 `both` 下遵循本机 BBR/TCP 或 QUIC 探测策略。
  `--start` 转发 QUIC 参数；`--quic-connections` 为常驻启动侧参数。
  见 `docs/persistent-server.md`。

## [0.3.0] - 2026-12-14

### 新增

- 多连接 QUIC 数据面：`qsync send --quic-connections 1..16`（默认 1）
  把用户态包处理分散到 N 条独立连接；`--quic-udp-buffer` 作为 UDP 缓冲
  总预算（默认 64 MiB）按连接均分。10GE LAN 新内核接收端 10 GiB N=8
  为 1076 MiB/s，老内核 3.10 接收端 519–537（inflight 4 588）；
  老内核 1 Gbps WAN 1 GiB N=4 保持链路速率并降低单连接 CPU，10 GiB
  N=4 为 N=1 的 94.9% 边界。见 `experiments/reports/m9-d3.md`。

### 变更

- 控制协议升到 v3：`ready.quic` 改为
  `{ports, cert_hash, connections}`；v2 客户端/服务端不再兼容。
- QUIC 失败语义首版为 fail-fast：任一连接失败终止传输，重跑按 bitmap
  续传；`.meta` 不记录连接数，TCP/QUIC 和 N↔1 可交叉续传。

### 文档

- 完成多连接 QUIC D3 发布验证：10GE LAN 新内核接收端 10 GiB N=8
  1076 MiB/s，老内核 3.10 接收端 519–537（inflight 4 588）；老内核
  1 Gbps WAN 10 GiB N=4 为 N=1 的 94.9% 边界。D-G1 通过，D-G2
  主矩阵通过；默认 1 连接和 `auto` 不变。见
  `experiments/reports/m9-d3.md`。

## [0.2.0] - 2026-12-13

### 新增

- `qsync send --blake3`：传输中计算源文件 BLAKE3-256，结束后向 stdout 输出
  b3sum 兼容的 `<hex>  <source>` 行；续传跳过的 chunk 由后台线程补算。
- QUIC 数据面：quinn 0.11（BBR）、TLS 1.3、临时自签证书和 BLAKE3 指纹
  pin；一条连接承载 N 条双向 stream，复用现有帧、AUTH、ACK 和续传语义。
- client `--protocol tcp|quic|auto` 和 server `--transport tcp|quic|both`；
  控制协议升到 v2，`ready` 报告 `tcp_port`/`quic`，`file_info` 带
  `transport`。

### 变更

- 默认数据面改为 `--protocol auto`：发送端可用 BBR 时走 TCP+BBR；
  不可用时探测 QUIC，RTT ≥ 10 ms 或握手丢包选 QUIC，否则 TCP。UDP
  不可达或握手超时回退 TCP；证书/TLS 错误不回退。
- client 在 info 级别输出 `data transport selected`，记录请求协议、
  server transport、BBR 探测结果和最终数据面，便于诊断 `auto` 选择。
- SSH 控制通道设置 `ServerAliveInterval=15`/`ServerAliveCountMax=4`，
  避免老内核 CUBIC 10 GiB 等慢速长传输中，空闲控制连接被 NAT/防火墙
  丢弃导致传输完成后 `finish` 失败。
- release/CI 构建安装 `musl-tools` 并显式使用 `musl-gcc`；CI 增加静态
  musl 构建和 `NEEDED` 检查。发布 tarball 增加
  `THIRD_PARTY_LICENSES.md`，包含 quinn-proto BBR 代码的 BSD 声明。
- checkpoint 默认值从 256 MiB/2 s 降到 16 MiB/100 ms，缩短
  `ACK_COMMIT` 等待，修复 QUIC 多 stream 下的组提交屏障。Q5 复测：
  Q-G1 108.6 vs TCP+CUBIC 7.9 MiB/s（13.7×）。见
  `experiments/reports/m9-q5.md`。
- 未显式指定时，QUIC 的 `--chunk-size` 默认 8 MiB、`--inflight-chunks`
  默认 1；TCP 仍为 16 MiB/2。默认值 10 GiB 复验 QUIC 101.2 vs TCP+BBR
  110.3 MiB/s（91.8%），Q-G2 通过；LAN 205.7，老内核 WAN 95.0 且
  正确选 QUIC，无回退。
- QUIC UDP socket buffer 请求从 32 MiB 提高到 64 MiB（内核翻倍为
  128 MiB）。把两端 `net.core.rmem_max`/`wmem_max` 提到 128 MiB 后，
  10GE LAN 10 GiB 从约 205 提升到 218–222 MiB/s，`RcvbufErrors`
  归零；WAN 10 GiB 保持 101.3（91.6%），无回退。
- QUIC 数据帧改为零拷贝写路径：sender 直接在池化缓冲中构建帧，
  由 `Bytes::from_owner` 交给 quinn `write_chunk`。10 GiB 首次触页从
  281 万降到 21 万，10GE LAN 227.3 MiB/s；WAN 交替 103.3 vs TCP+BBR
  110.0（93.9%）。TCP 路径不变。

### 已知限制

- 显式 QUIC 在新内核和 10GE LAN 上仍低于 TCP（T2 后 10 GiB 新内核约
  93.9% TCP+BBR；10GE LAN 约 227 vs 1121 MiB/s）。默认 `auto` 在这些
  场景仍选 TCP；QUIC 主要用于无法启用内核 BBR 的 WAN 发送端。

### 安全

- QUIC 数据面加密；`auto` 可能选择或回退到明文 TCP。需要强制加密时
  使用 `--protocol quic`（失败即失败）或 VPN/受控隧道。

## [0.1.1] - 2026-12-12

### 新增

- 传输进度行：百分比、已传/总大小、速率和 ETA；TTY 每秒原地刷新，非 TTY
  每 10 秒或每 10% 输出一行。
- 数据面 IPv4/IPv6 双栈监听；远端 IPv6 仍写成 `user@[addr]:path`。

### 变更

- server 默认绑定 `[::]` 并清除 `IPV6_V6ONLY`，IPv6 不可用时回退 `0.0.0.0`。

## [0.1.0] - 2026-12-12

首个发布版本。

### 新增

- 单文件、多 TCP 连接、可断点续传的传输引擎：56 B 帧、BLAKE3-256 帧校验、
  默认 16 MiB chunk、每连接 2 个未提交 chunk、逐 chunk ACK。
- SSH 控制面与独立 TCP 数据面；`qsync send` 通过 SSH 启动一次性
  `qsync server --stdio`，传输结束后 server 退出。
- `.qsync.part`/`.qsync.meta` 续传：bitmap、原子 meta、`fdatasync`、
  `renameat2(RENAME_NOREPLACE)`，以及 `ENOSYS` 时的 `hard_link` + `unlink`
  回退；支持 kill -9 后的崩溃残局恢复。
- 可配置参数：并行连接数、chunk 大小、内存预算、checkpoint 阈值与间隔、
  in-flight chunk、连接/空闲超时、数据端口段。
- 内存预算检查：`min(--memory-limit, MemAvailable × 20%, 1 GiB)`，不足时
  退出码 2。
- 静态 `x86_64-unknown-linux-musl` 发布 tarball 与 `SHA256SUMS`。

### 安全

- v0.1 数据面是明文 TCP，只用于可信局域网；SSH 只保护控制面。
- 数据面仅支持 IPv4；IPv6 目标写法可解析，但 v0.1 不建立 IPv6 数据连接。

### 已知限制

- 仅 Linux x86_64；外部 OpenSSH 是唯一控制面入口。
- 只传单个普通文件；不支持目录、多文件、压缩、去重、增量同步。
- 不支持 TLS/QUIC/加密、自动重连、NAT 穿透、常驻 server 或 `qsync receive`。
- 不做默认全文件校验；正确性依赖帧/chunk 校验和最终提交语义。
