# QUIC 数据面设计与实施计划（M9）

> 状态：设计完成（2026-12-12）；Q0 栈验证通过（2026-12-12）；Q1 数据面
> 抽象、Q2 显式 QUIC、Q3 `auto`、Q4 产品路径矩阵完成（2026-12-13）；
> v0.2.0 已发布（2026-12-13）。Q5 把 checkpoint 默认改为 16 MiB/100 ms：
> Q-G1 通过（108.6 vs 7.9 MiB/s，13.7×）；P1 把 QUIC 默认 chunk/inflight
> 改为 8 MiB/1 后，UDP 缓冲和零拷贝写路径优化，10 GiB Q-G2 达到
> 93.9%（交替 103.3 vs TCP+BBR 110.0），10GE LAN 达到 227 MiB/s。
> 2026-12-13 完成多连接 D1 原型（§13）；2026-12-14 完成 D2 产品集成，
> 控制协议 v3、`--quic-connections` 和 `--quic-udp-buffer` 已进入产品，
> 默认仍为 1 连接。2026-12-14 完成 D3 发布验证：D-G1 通过，D-G2
> 主矩阵通过（10 GiB N=4 为 94.9% 边界）；10GE LAN 新内核接收端
> 10 GiB N=8 为 1076.0 MiB/s，老内核 3.10 接收端为 519–537（inflight 4
> 588）；老内核 1 Gbps WAN 1 GiB N=2/4 为 99.9/101.0。v0.3.0 已于
> 2026-12-14 发布。默认和 `auto` 策略不变。
> 剩余问题、P2+ 方向、外部产品参考和库选型见
> §12.2～§12.6 和 [Q5 报告](../experiments/reports/m9-q5.md)、
> [D2 报告](../experiments/reports/m9-d2.md)、
> [D3 报告](../experiments/reports/m9-d3.md)。v0.3.0 后后续工作：
> 先做 W1（§12.6），P6 条件启动，P5 挂起至 100G 目标明确；统一优先级见
> [roadmap.md](roadmap.md) §10。W1-0 已完成（2026-12-14）：10G WAN
> 10 GiB N=16 产品基线 325.3 MiB/s，接收端锁/Futex 约 38.2%、UDP
> rcvbuf 错误约 1.06–1.18M。W1-1 完成（2026-12-14/15）：接收端
> 锁/Futex 主因是 musl malloc/free 锁竞争；mimalloc/jemalloc 将
> N=16 提升约 5–7% 至 367–375 MiB/s，未达 W1-2 门槛 447.7 MiB/s；
> 通用回归中 10G WAN N=8 回退约 8–10%，TCP/1 Gbps WAN 无吞吐收益
> 且 CPU/RSS 上升。停止分配器替换方向，不改默认。P6（W2）主 A/B
> 完成（2026-12-15）：10G WAN 10 GiB N=1/4/8 下 quinn BBRv1 中位数
> 122.1/281.8/343.0 MiB/s，noq BBRv3 为 96.6/201.7/243.8（回退约
> 21–29%），s2n BBRv2 为 98.0/195.5 / N=8 0/3 成功（回退约 20–31%
> 且 N=8 超时），主门槛未通过；停止 P6，继续 quinn，不改默认、不启动
> P5。见 §12.6 和 [W1-0 报告](../experiments/reports/m9-w1.md)、
> [W1-1 报告](../experiments/reports/m9-w1-1.md)、
> [P6 报告](../experiments/reports/m9-w2-p6.md)。
> 范围：在现有 TCP 数据面之外增加 QUIC 数据面；两者编入同一个
> `qsync` 二进制，按传输模式选择。  
> 依据：[M8 QUIC 评估报告](../experiments/reports/m8-quic.md)、
> [路线图](roadmap.md)、[v0.1 实现规格](v0.1-implementation-spec.md)。

## 1. 定位

QUIC 数据面只用于**发送端无法启用内核 BBR 的 WAN 场景**，不是 TCP 的全面
替代：

- 新内核（BBR 可用）：继续 TCP+BBR。M8 中 100 ms/0.1% 丢包下 TCP+BBR
  105.0 MiB/s，QUIC 65.8 MiB/s；1% 丢包 86.7 vs 54.3。
- 老内核（无 BBR）：QUIC+BBR 相对 CUBIC 有 8～35× 收益；M8 中 10 GiB、
  100 ms/0.1% 下 65.5 vs 8.0 MiB/s。
- 10GE LAN：继续 TCP。M8 中 TCP 1094 MiB/s，QUIC 202 MiB/s。

即使后续 quinn 的 BBRv1 实测能接近新内核 TCP+BBR，新内核和 LAN 仍不默认
切到 QUIC：LAN 用户态开销大，CPU 成本更高，TCP+BBR 已接近线速。

M8 使用 quiche BBRv2；本设计改用 quinn 的 BBRv1，原因是 BBRv2 的稳态丢包
响应是 M8 中新内核 0.1% 丢包差距的主要来源。该判断必须在 Q0 用实测验证，
不能直接假定 quinn 与新内核 TCP+BBR 持平。

Q0 已用 quinn 0.11.12 实测（2026-12-12）：老内核 10 GiB、100 ms/0.1%
下 QUIC+BBR 106.3 MiB/s，TCP+CUBIC 7.5 MiB/s（14.18×）；新内核
10 GiB 下 QUIC 87.5 MiB/s，TCP+BBR 105.9 MiB/s（82.6%，低于 85%
目标；1 GiB 筛选为 86.2%）。Q-G2 不阻塞 M9，因为新内核 `auto` 仍选
TCP+BBR；显式强制 QUIC 的新内核平替需在 Q4 再评估。静态 musl 二进制
在 3.10 可运行。详见 [Q0 报告](../experiments/reports/m9-q0.md)。

## 2. 目标与非目标

### 2.1 目标

- TCP 和 QUIC 数据面共存于一个二进制，可用参数选择。
- 老内核 WAN 自动选择 QUIC；新内核自动保持 TCP+BBR。
- 复用现有 56 B 帧、BLAKE3、AUTH、ACK_COMMIT、checkpoint 和续传语义。
- QUIC 数据传输加密，证书通过 SSH 控制面分发并 pin，不引入 PKI。
- 1 Gbps WAN、100～200 ms RTT、0.1%～1% 丢包范围内可用。

### 2.2 非目标

- 不用 QUIC 替代新内核或 LAN 的 TCP。
- 不做 UDP 打洞、NAT 穿透、中间盒探测或路径自动切换。
- 不做 0-RTT、会话恢复、连接迁移。
- 不做传输中途切换、自动重连；常驻 server 的 QUIC 支持见
  [persistent-server.md](persistent-server.md)（每会话独立 endpoint，不跨
  会话复用连接）。
- 不把 QUIC 加密作为 `--encrypt` 的产品语义；`--encrypt` 仍只接受 `off`。
- 不承诺 10/25/40/100GE WAN；高带宽用户态 QUIC 需单独评估。

## 3. CLI 与选择策略

### 3.1 参数

| 侧 | 参数 | 取值 | 默认 |
|---|---|---|---|
| client | `--protocol` | `tcp` / `quic` / `auto` | `auto` |
| server | `--transport` | `tcp` / `quic` / `both` | `tcp` |

- Q3 起 CLI 默认为 `auto`；显式 `tcp`/`quic` 不经过选择逻辑。
- `--protocol tcp`：`qsync send` 以 `server --transport tcp` 启动远端。
- `--protocol quic`：以 `server --transport quic` 启动远端；不提供 TCP 回退。
- `--protocol auto`：
  1. 启动 SSH/server 前探测本机 TCP 能否设置 BBR。
  2. 能设置 BBR → 以 `server --transport tcp` 启动，走 TCP+BBR，不创建 QUIC。
  3. 不能设置 BBR → 以 `server --transport both` 启动，保留 TCP 回退并探测
     QUIC。
- server 的 `--transport` 由 `qsync send` 传入；手工调试时也可直接使用。

### 3.2 BBR 探测

- 创建临时 TCP socket，`setsockopt(TCP_CONGESTION, "bbr")`；成功即认为本机
  可使用 BBR。
- `auto` 选择 TCP 时，实际数据 socket 也设置 BBR；只影响 qsync 进程的
  socket，不修改系统 sysctl。
- 显式 `--protocol tcp` 不覆盖系统拥塞控制设置。
- 探测失败但网络是 LAN 时，`auto` 仍可能进入 `both`；由 QUIC 握手 RTT
  门槛决定最终走 TCP，避免 LAN 误切 QUIC。

### 3.3 QUIC 探测与 RTT 门槛

server 以 `both` 启动后，client 在发送 `file_info` 前完成一次 QUIC 握手：

1. 校验证书指纹。
2. 读取握手 RTT；握手期间出现丢包重传也视为有丢包。
3. RTT ≥ 10 ms 或握手有丢包 → 选择 QUIC。
4. RTT < 10 ms 且无丢包 → 关闭 QUIC，选择 TCP。
5. 握手超时、UDP 不可达 → 回退 TCP。
6. 证书指纹不匹配、TLS alert → 直接失败，不回退。

10 ms 是内部常量，先用该值；Q0/Q4 根据实测调整。低 RTT 但高丢包的路径
可用显式 `--protocol quic` 覆盖。

不在传输前测量丢包率：短探测包无法可靠测出 0.1% 丢包，按 RTT 和握手丢包
信号判断更稳定。老内核、长 RTT、高丢包正是 M8 中 QUIC 收益最大的区间。

### 3.4 选定后的行为

- client 在 `file_info.transport` 中发送最终选择，只发送 `tcp` 或 `quic`。
- server 关闭未选中数据面：
  - `transport=tcp`：关闭 QUIC endpoint/连接，使用 TCP 监听。
  - `transport=quic`：关闭 TCP 监听，使用已建立的 QUIC 连接。
- 不支持传输中途切换。

## 4. 控制协议 v2（历史）

> D2（2026-12-14）已把协议升到 v3：`ready.quic` 改为
> `{ports, cert_hash, connections}`，当前实现见 §13.3。本节保留 v2 的
> 设计背景，不代表当前 wire format。

v2 不考虑旧版本兼容；它把 `PROTOCOL_VERSION` 直接从 1 升到 2，删除按需
协商和旧/新二进制兼容分支。

### 4.1 ready

```json
{
  "type": "ready",
  "protocol": 2,
  "token": "<64 hex>",
  "tcp_port": 41000,
  "quic": {"port": 41000, "cert_hash": "<64 hex>"}
}
```

- `tcp_port` 和 `quic` 至少有一个非空。
- `tcp` 模式：`tcp_port` 有值，`quic` 为 null。
- `quic` 模式：`tcp_port` 为 null，`quic` 有值。
- `both` 模式：两者都有；QUIC 初始化失败时降级为 TCP，`quic` 为 null，
  并在 stderr 记录原因。
- `quic` 模式初始化失败（UDP 绑定、证书生成等）：server 在 `ready` 前
  返回 `error` 并以非零退出；client 报启动失败。
- `cert_hash` 是证书 DER 的 BLAKE3-256，小写十六进制。

### 4.2 file_info

新增必填字段：

```json
{"type": "file_info", "transport": "tcp", "...": "..."}
```

- 只允许 `tcp` 或 `quic`；`auto` 只存在于 CLI，不进入控制协议。
- server 校验所选传输在本次 `ready` 中可用；不匹配按协议错误处理。
- `config`、`finish`、`result` 字段不变。

### 4.3 兼容性

- 现有 qsync 尚未部署，不做旧 client/server 组合测试。
- `PROTOCOL_VERSION` 从 1 升到 2；版本不匹配按退出码 9 处理。
- 删除 `quic_prepare`、`quic_ready`、能力位和旧/新兼容矩阵。

## 5. 数据面映射

### 5.1 连接与 stream

- 默认一条 QUIC 连接承载 N 条双向 stream；N = `--parallel`（1～32，默认 8）。
  D2 起显式 `--quic-connections M` 可用 M 条独立连接，stream 仍按总
  `--parallel` 分配后扁平化，见 §13。
- 一条 stream 等价现有的一条 TCP 数据连接：独立发送 `AUTH`、接收
  `AUTH_OK`、发送 `CHUNK_DATA`、接收 `ACK_COMMIT`。
- 一个 chunk 整体绑定到一条 stream，按顺序发送该 chunk 的所有 1 MiB 帧；
  不把一个 chunk 的帧拆到多条 stream。
- 共享 `ChunkScheduler`、`Bitmap`、`TransferMeta` 和 commit coordinator；
  每个 stream 的 in-flight chunk 上限仍由 `--inflight-chunks` 控制。
- QUIC 连接级拥塞控制由 quinn 统一管理，N 条 stream 共享一个 BBR 实例。

M8 原型把 1 MiB 帧轮转分配到 8 条 stream；产品实现必须改为整 chunk 绑定，
否则接收端“每连接同一时刻只有一个进行中 chunk”的状态机不成立。两种调度
的性能不能直接等同，Q4 必须按产品语义重测。多连接方案见 §13，默认
`--quic-connections 1`，未改变本节行为。

### 5.2 帧与 checkpoint

- 56 B 帧头、`CHUNK_DATA`/`AUTH`/`AUTH_OK`/`ACK_COMMIT`/`ERROR` 不变。
- 接收端仍按绝对 offset `write_at`，按 chunk 计算哈希，按 checkpoint 阈值
  持久化，ACK_COMMIT 仍在 `fdatasync` 和 meta 持久化之后发送。
- 已提交 chunk 重传仍幂等；ACK 丢失、kill -9、rename 崩溃残局语义不变。
- `.meta` 不记录 transport；同一传输可在 TCP 和 QUIC 之间交叉续传。

### 5.3 流控与缓冲

- QUIC 连接接收窗口约 32 MiB，stream 接收窗口 4～8 MiB；按 1 Gbps×RTT
  的 BDP 调优，不照搬 M8 原型的 256 MiB 窗口。
- UDP socket `SO_RCVBUF`/`SO_SNDBUF` 请求 64 MiB（内核翻倍为 128 MiB）；
  需要 `net.core.rmem_max`/`wmem_max` ≥ 64 MiB，否则被截断并告警。10GE
  LAN 实测 64 MiB 缓冲使 p8 QUIC 从 205 提升到 218–222 MiB/s，
  `RcvbufErrors` 从每 10 GiB 约 82 万降到 0。
- QUIC 缓冲计入 `--memory-limit` 预算；实现时更新 `resource.rs` 的 required
  计算。
- QUIC idle timeout 与 `--idle-timeout` 对齐；不做 keepalive。

## 6. TLS 与认证

- server 每次启动生成一次性 ECDSA P-256 自签证书；私钥只在内存，不落盘。
- `ready.quic.cert_hash` 是证书 DER 的 BLAKE3-256，经 SSH 控制面下发。
- client 用 rustls 自定义 `ServerCertVerifier` 做证书指纹 pin；不依赖 CA，
  不校验主机名；ALPN 固定 `qsync/1`，SNI 使用 `qsync`。
- 现有 `AUTH(transfer_id, token)` 保留在每条 stream 内，作为传输层认证之外
  的会话校验。
- 不使用 0-RTT、会话恢复或连接迁移。
- 安全边界：QUIC 数据面加密；TCP 数据面仍是可信路径/VPN 内的明文。`auto`
  回退 TCP 可能把 WAN 传输降为明文，需要强制加密时使用 `--protocol quic`
  并接受失败即失败。
- 证书错误不降级，避免主动攻击者通过阻断 UDP 把流量降级到明文 TCP。

## 7. 技术栈

### 7.1 选型

采用 quinn 0.11 + rustls/ring + rcgen：

| 维度 | quinn | quiche 0.30 |
|---|---|---|
| 拥塞控制 | BBRv1 移植（Chromium/quiche `bbr_sender.cc`） | BBRv2/gcongestion |
| 与内核 BBR 关系 | 同属 BBRv1，理论上更接近 | BBRv2 丢包响应是 M8 G2 失败主因 |
| 构建 | 纯 Rust + ring；musl 需要 `musl-gcc` | BoringSSL C++，需要 cmake/libclang |
| 证书校验 | rustls 自定义 verifier 简单 | BoringSSL 自定义校验更重 |
| M8 实测 | 未测 | 0.1% 丢包下为 TCP+BBR 的 65～68% |

- quinn 默认拥塞控制不是 BBR；必须通过 `TransportConfig` 显式设置
  `BbrConfig`。
- quinn 的 BBR 文件为 BSD-3-Clause；发布物增加第三方许可证说明。
- release 静态 musl 构建需要 `musl-gcc`（ring 的 C/asm）；构建镜像和 CI
  必须安装 `musl-tools` 并设置 `CC_x86_64_unknown_linux_musl`。
- Q0 测量二进制大小和构建时间；不设硬性上限。

### 7.2 Q0 门槛

Q0 不通过则不进入 Q1：

1. quinn 静态 musl 二进制能在目标老内核（CentOS 7 3.10）运行。
2. loopback 1 GiB 传输 SHA-256 一致。
3. 1 Gbps、100 ms、0.1% 丢包下，quinn BBR 相对 TCP+CUBIC 达到
   ≥ 40 MiB/s 且 ≥ 4×。
4. CPU 不超过单核，内存可被 `--memory-limit` 覆盖。
5. quinn BBR 与 kernel BBR 的对比数据足以判断 Q-G2 是否值得继续。

若不通过，重新评估 quiche 或停止 M9；不带着未验证的栈进入产品代码。

Q0 结果（2026-12-12）：第 1～4 项通过，第 5 项数据充分。静态 musl 在
3.10 运行；loopback 1 GiB SHA-256 一致；老内核 10 GiB、100 ms/0.1%
下 QUIC 106.3 MiB/s vs TCP+CUBIC 7.5（14.18×）；客户端 CPU 为单核
95%、峰值 RSS 46 MiB，服务端 86%、60 MiB。新内核 10 GiB 下 QUIC
87.5 MiB/s vs TCP+BBR 105.9（82.6%），1 GiB 筛选为 86.2%；10 GiB
未达 Q-G2 的 85% 目标。Q-G2 不阻塞 M9：新内核 `auto` 仍选 TCP+BBR，
老内核路径才是 M9 的主目标。CPU 在 1 Gbps 附近已接近单核，Q-G6 需
实测产品路径；1%/突发丢包、LAN 和产品映射留到 Q4。详见
[Q0 报告](../experiments/reports/m9-q0.md)。

## 8. 代码结构

### 8.1 qsync-core

保持不依赖 quinn/tokio：

- 新增 `DataStream`：
  ```rust
  pub struct DataStream {
      pub reader: Box<dyn std::io::Read + Send>,
      pub writer: Box<dyn std::io::Write + Send>,
      finish: Arc<dyn Fn() + Send + Sync>,
      shutdown: Arc<dyn Fn() + Send + Sync>,
  }
  ```
  `finish` 半关闭写方向，让对端读到 EOF；`shutdown` 双向中止，用于取消
  阻塞 worker。
- `send()` 保留 TCP 入口，内部转为 `send_streams()`。
- `Receiver::run(listener)` 保留，新增 `run_streams()` 和
  `run_streams_with_cancel()`。
- `sender_worker` 和 `handle_connection` 从 `TcpStream` 泛化为
  `Read + Write`；AUTH、帧、chunk、ACK 逻辑不重写。
- TCP adapter 负责 clone socket、`finish`/`shutdown` 钩子和 `DataStream`
  包装，对外行为不变。

### 8.2 qsync

新增 QUIC 传输模块 `crates/qsync/src/quic.rs`，依赖 quinn：

- 模块持有独立的多线程 tokio runtime（1 个 worker）；endpoint、连接和
  stream 都挂在 runtime 上。
- 阻塞适配：`QuicReader`/`QuicWriter` 实现 `Read`/`Write`，每次读写用
  `Handle::block_on` 驱动 quinn 的 `RecvStream::read`/`SendStream::write_all`；
  quinn 的流控提供背压，不需要额外通道，也不把 async 泄漏进 core。
- `SendStream::finish()` 对应 TCP 半关闭；取消时关闭整条连接，阻塞读写
  返回错误。runtime 由 `Arc` 持有，最后一个 stream/session 释放后才退出。
- server：
  1. 按 `--transport` 绑定 TCP/UDP，生成一次性证书，发送 v2 `ready`。
  2. `both` 模式下在 `ready` 后后台接受一条 QUIC 连接，供 client 在
     `file_info` 前做握手探测；`quic` 模式在 `config` 后接受连接。
  3. 等待 `file_info.transport`；校验所选传输在本次 `ready` 中可用。
  4. `Receiver::prepare` 后关闭未选中的数据面。
  5. TCP 走 `run(listener)`；QUIC 复用已接受的连接 + N 条 stream，走
     `run_streams(streams)`。
- client：
  1. `--protocol tcp|quic|auto` 选择远端 `--transport`；`auto` 使用本机
     BBR 探测和 `both` 下的 QUIC 握手选择。
  2. 读取 `ready`；`auto` 在 `file_info` 前完成 QUIC 探测，探测连接复用
     为数据连接。
  3. 发送 `file_info{transport}`；收到 `config` 后建立 N 条 TCP 连接或
     1 条 QUIC 连接的 N 条 stream，随后开始数据面。

多连接实现见 §13.8；默认仍是 1 条连接，显式
`--quic-connections N` 使用 N 条；`auto` 只会在 `file_info` 前建立第一条
探测连接，收到 `config` 后再补建其余连接。

### 8.3 超时

- `--connect-timeout` 用于 TCP connect 和 QUIC 握手。
- QUIC idle timeout 与 `--idle-timeout` 一致。
- 不使用自动重连；失败后按现有退出码和续传模型处理。

## 9. 失败与恢复

- QUIC 连接失败、stream 错误、帧校验失败：按现有模型终止整个传输，退出码
  4 或 6；重跑按 bitmap 续传。
- 不支持传输中途切换；重跑可以选择不同 transport。
- `auto` 回退只发生在 QUIC 握手超时、UDP 不可达或 server 侧 QUIC 初始化
  失败时；回退后走 TCP。
- 证书指纹错误、TLS alert 不回退。
- server 重启后证书和端口变化；client 重新读取 `ready`，续传不依赖旧证书。
- UDP 被防火墙阻断：`auto` 回退 TCP 并告警；显式 `quic` 返回数据连接错误，
  提示放行 UDP 或改用 TCP。
- 容器/NAT 部署需要同时放行 TCP 和 UDP 数据端口；设计文档不记录具体部署
  环境细节。

## 10. 验收标准

1. **Q-G1（硬门槛）**：老内核发送端，1 Gbps、100 ms、0.1% 丢包、10 GiB，
   QUIC ≥ 40 MiB/s 且 ≥ 4× TCP+CUBIC。
2. **Q-G2（目标）**：新内核发送端，100 ms、0.1% 丢包，QUIC ≥ 85%
   TCP+BBR。不达标不阻塞发布，因为 `auto` 在新内核仍选 TCP；报告实际比例
   和原因。Q0 10 GiB 实测 82.6%（1 GiB 筛选 86.2%），未达标；Q4 用产品
   路径复测，并评估是否有必要为显式 QUIC 调优。
3. **Q-G3（回归）**：现有 TCP 测试全过，吞吐相对 v0.1.1 在噪声范围内；
   LAN `auto` 必须选 TCP。
4. **Q-G4（正确性）**：1 MiB/64 MiB/1 GiB loopback SHA-256 一致；
   10%/50%/90% `kill -9` 续传；QUIC↔TCP 交叉续传；无 `.part`/`.meta`
   残留。
5. **Q-G5（选择策略）**：新内核→TCP+BBR；老内核长 RTT WAN→QUIC；老内核
   LAN→TCP；UDP 被挡→auto 回退、显式 quic 失败；证书错误→失败不降级。
6. **Q-G6（资源）**：1 Gbps 下 QUIC 发送端不超过单核；峰值内存含 QUIC
   缓冲后不超过 `--memory-limit`。

### 10.1 测试矩阵

- server `tcp` + client `tcp`。
- server `quic` + client `quic`。
- server `both` + client `auto`：
  - QUIC 握手 RTT 高 → QUIC；
  - RTT 低 → TCP；
  - 握手超时 → TCP；
  - 证书指纹错误 → 失败；
  - QUIC 初始化失败 → `ready` 无 quic，TCP。
- `auto` + BBR 可用：server 以 `tcp` 启动，确认未创建 UDP/证书。
- `server quic` 初始化失败：启动错误，无 TCP 静默降级。
- QUIC 传输不建立 TCP 数据连接；TCP 传输不建立 UDP/QUIC endpoint。
- QUIC/TCP 交叉续传、kill -9、SHA-256、无 sidecar 残留。
- 容器 NAT 环境补 UDP DNAT/防火墙验证。

## 11. 实施阶段

### Q0 栈验证（已完成，2026-12-12）

1. 在 `prototypes` 增加 quinn/rustls/ring/rcgen/tokio 依赖和 `m9`
   feature；Q0 不动 `crates/qsync`，避免把未验证的栈带入生产。
2. 用 `musl-gcc` 构建 `x86_64-unknown-linux-musl` 静态二进制。
3. 在目标老内核上运行 loopback 1 GiB；确认 ring/quinn 兼容 3.10。
4. 用 netem 复测 1 Gbps、100 ms、0.1% 丢包：quinn BBR vs TCP+CUBIC，
   记录吞吐、CPU、内存。
5. 对比 quinn BBR 与 kernel BBR，判断 Q-G2 预期。
6. 输出 Q0 报告；不通过则停止或重新评估 quiche。

结果：全部通过，进入 Q1。代码位于
`prototypes/src/bin/m9_quic.rs`（feature `m9`），实验入口为
`experiments/scripts/run_m9_q0.py`；报告见
[`experiments/reports/m9-q0.md`](../experiments/reports/m9-q0.md)。

### Q1 数据面抽象

状态：已完成（2026-12-12）。

1. 在 `qsync-core` 引入 `DataStream`、`send_streams`、`run_streams`。
2. 把 sender/receiver worker 泛化为 `Read + Write`；TCP adapter 保持现有
   行为。
3. 保留所有现有测试，补通用传输测试和 TCP 吞吐回归检查。
4. 本阶段不改变 CLI、控制协议或用户可见行为。

### Q2 显式 QUIC

状态：已完成（2026-12-13）。

1. 控制协议升到 v2：`ready` 的 `tcp_port`/`quic`，`file_info.transport`。
2. server 实现 `--transport tcp|quic|both` 和三种启动路径。
3. client 实现 `--protocol quic`：握手、证书 pin、N 条 stream。
4. 实现 QUIC 连接/stream 的阻塞适配器和取消路径。
5. loopback、1 GiB、kill -9、交叉续传测试。
6. 此时 `auto` 尚未启用，只验证显式 QUIC。

实现说明：`quic.rs` 用多线程 tokio runtime + `Handle::block_on` 做阻塞
适配；证书 pin 失败直接报错。自动化覆盖 IPv4/IPv6 loopback、blake3、
从已有 meta 交叉续传和证书 pin 单测；手工验证 1 GiB loopback（release
musl、本机 Docker：4 MiB chunk 174.6 MiB/s，16 MiB chunk 110.2 MiB/s）
和 kill -9 后 16 个 chunk 续传。loopback 数字只证明功能与大致带宽，Q4
必须用真实 WAN、产品 chunk 映射和默认参数重测。`--transport both` 的
自动选择留到 Q3。

### Q3 auto 策略

状态：已完成（2026-12-13）。

1. 实现本机 BBR 探测和 server 模式映射。
2. 实现 `both` 下的 QUIC 握手 RTT 门槛、丢包信号和 TCP 回退。
3. 实现证书错误不回退、显式 quic 不降级。
4. 更新 CLI 帮助、用户指南、防火墙说明和安全边界。
5. 补选择策略和故障测试。

实现说明：`--protocol` 默认 `auto`。发送端用临时 TCP socket 的
`TCP_CONGESTION=bbr` 探测；成功时以 `--transport tcp` 启动，并只在本进程
的数据 socket 设置 BBR，不修改系统 sysctl；失败时以 `--transport both`
启动。server 在 `both` 下于发送 `ready` 后后台接受一条 QUIC 连接；client
在 `file_info` 前完成握手并读取 RTT/丢失包，选择 QUIC 时复用该连接，
选择 TCP 时关闭连接。10 ms 门槛、回退和证书错误规则见 §3.3。自动化覆盖
选择规则、证书 mismatch 分类和 loopback 探测路径；手工 netem 60 ms
验证 auto 选 QUIC 并完成 18 MiB 传输，UDP 阻断验证 auto 回退 TCP、显式
quic 失败。测试内核没有 BBR，auto+BBR 路径留 Q4 在目标内核验证。Q3 没有
新增依赖或 C 代码，静态 musl 构建沿用 Q2 结果，Q4 在 release 流程复核。

### Q4 WAN 矩阵与发布

状态：完成（2026-12-13）。产品路径矩阵、容器 NAT/UDP 和 loopback
验证完成；v0.2.0 已发布；Q-G1 通过（10 GiB 53.4 vs 7.2 MiB/s，7.4×），
Q-G2 53.8% 未达 85% 但非阻塞，Q-G6 在满 1 Gbps 下仍有风险。见
[Q4 报告](../experiments/reports/m9-q4.md)。

1. 用真实产品二进制重跑 M8 矩阵：老内核、新内核、LAN、0.1%/1%/突发丢包、
   1/10 GiB。
2. 补容器 NAT/防火墙 UDP 验证。
3. CI/release 构建加入 `musl-gcc`；确认静态二进制可在目标环境运行。
4. 记录二进制大小、CPU、内存和第三方许可证。
5. 完成 M9 报告和路线图决策记录。

构建与许可证（2026-12-13）：release/CI 安装 `musl-tools` 并显式设置
`musl-gcc`/linker；CI 增加静态 musl 构建和 `NEEDED` 检查；发布 tarball
增加 `THIRD_PARTY_LICENSES.md`，记录 quinn/rustls/ring 等依赖许可证和
quinn-proto BBR 代码的 BSD-3-Clause 声明。产品路径 WAN/NAT/资源结果见
[Q4 报告](../experiments/reports/m9-q4.md)。

### Q5 checkpoint 优化与剩余问题

状态：完成（2026-12-13）。Q5 只改 checkpoint 默认值（256 MiB/2 s →
16 MiB/100 ms），没有改协议、窗口或适配器。真实二进制复测 Q4 矩阵：
Q-G1 通过（老内核 10 GiB QUIC 108.7 vs TCP+CUBIC 7.9 MiB/s，
13.8×；TCP 为 nohup keepalive 重跑的有效值）；
Q-G2 同轮 82.2%（QUIC 90.7 vs TCP+BBR 110.3），仍低于 85% 但非阻塞；
10GE LAN QUIC 180–197 vs TCP 1106–1112；老内核 LAN QUIC 139–145。
Q-G6 仍是风险：老内核 QUIC 约 100 MiB/s 时 101–107% 单核。
详见 [Q5 报告](../experiments/reports/m9-q5.md)。

Q4 的主要损失是 checkpoint 组提交屏障：`maybe_commit` 要等所有 worker
空闲或 256 MiB/2 s，`ACK_COMMIT` 才能发出；8 stream 时很难同步。修复后
产品已追平 Q0 异步原型（82.6%），剩余 Q-G2 差距主要来自 quinn BBR/
TLS/帧处理相对内核 BBR，不是 qsync 文件层。

P1（2026-12-13）10 GiB 决定性单元：8 MiB chunk + p8 + inflight1
中位数 99.8 MiB/s，为 TCP+BBR 的 90.2%，稳定通过 Q-G2；16 MiB/i1
中位数 94.8 压线，8 MiB/i2 为 90.9。LAN 1 GiB 为 203.9、10 GiB 为
200.0（TCP 1120.8），老内核 WAN 1 GiB 为 97.6 且 CPU 98–99%
（低于 16 MiB/i2 的 102–107%），均无回退。已把“未显式指定时 QUIC 默认 8 MiB/inflight1”作为产品默认；
TCP 默认不变。q6 默认值复验（不传两个参数）：10 GiB QUIC 100.1/102.3
（中位数 101.2）vs TCP 110.3，**91.8%**，SHA 通过；老内核 10 GiB
108.6，LAN 1 GiB 205.7、10 GiB 200.0（TCP 1120.8），老内核 WAN
`auto` 正确选 QUIC 并得到 95.0、CPU 89–92%。T1 把 UDP socket buffer
请求提高到 64 MiB（rmem_max 128 MiB）后，LAN 10 GiB 为 218–222，
`RcvbufErrors` 从约 82 万/10 GiB 降到 0，线上开销从 18.4% 降到 6.5%；
WAN 10 GiB 101.3（91.6%）持平。

T2（2026-12-13）消除 quinn 对 slice 写入的 `to_owned` 复制：QUIC 数据帧
通过 `StreamWrite::send_frame` 以 `Bytes::from_owner` 交出池化缓冲，
sender 直接在池化缓冲中构建帧，quinn 发送完成后归还。10 GiB LAN
227.3（两轮 227.6/227.0），minor fault 从 281 万降到 21 万，发送端
0.91 核；线上开销 3.6%。WAN 10 GiB 交替 A/B：q8 101.3/101.5 vs
q9 103.9/102.6，中位数 **103.3 vs 110.0（93.9%）**；老内核 110.4
（13.9× CUBIC），SHA 均通过。TCP 仍走默认复制。

P2 的 stream/connection window 不再用于补 Q-G2，
`worker_threads`/多连接见 §12.2。

## 12. 风险与开放项

- **quinn BBR 性能**：Q4 产品路径 10 GiB 新内核 QUIC 56.6 vs TCP+BBR
  105.2（53.8%）；Q5 checkpoint 修复后 82.2%（90.7 vs 110.3）；P1 的
  QUIC 默认 8 MiB/inflight1 后 101.2 vs 110.3（91.8%，Q-G2 通过）；
  老内核 108.6 vs TCP+CUBIC 7.9（13.7×）。剩余绝对差距仍来自 quinn
  栈/BBR，不是 checkpoint。新内核 `auto` 保持 TCP+BBR。P2+ 见 §12.2。
- **单连接多 stream vs N 条 TCP 连接**：共享拥塞控制可能改变丢包响应；
  Q4 产品数据显示差距明显，后续再评估 N 条 QUIC 连接、stream 窗口或
  批量化 `block_on`。
- **用户态 CPU**：1 Gbps 下可能接近单核，老内核尤其明显；Q4 老内核
  1 GiB 58.2 MiB/s（0.49 Gbps）时约 62%，10 GiB 53.4 MiB/s 时 59.2%，
  线性外推到 1 Gbps 约 127-132%，Q-G6 未在满 1 Gbps 下通过。10 Gbps
  不在本设计范围。
- **async/阻塞桥接**：`Handle::block_on` 逐次驱动读写，取消路径必须避免
  死锁；Q4 连续 20 次 64 MiB QUIC loopback 传输无死锁，接收端 pidstat
  峰值约 128% 单核，仍需 profiling。
- **中间盒**：UDP QoS/阻断、NAT 超时、PMTU 只做基础回退；Q4 容器
  DNAT/MASQUERADE 已验证 QUIC、UDP 阻断回退和显式 QUIC 失败；硬件
  防火墙和真实 WAN 仍需部署验证。
- **构建与许可证**：已处理。release/CI 安装 `musl-tools` 并显式设置
  `musl-gcc`/linker；CI 增加静态 musl 构建和 `NEEDED` 检查；发布 tarball
  增加 `THIRD_PARTY_LICENSES.md`，记录 quinn/rustls/ring 等依赖许可证和
  quinn-proto BBR 代码的 BSD-3-Clause 声明。Q4 记录二进制大小。
- **RTT 门槛**：10 ms 保留。Q4 真实 LAN 握手 RTT 为 1.8-2.6 ms（选 TCP），
  WAN 为 102.5 ms（选 QUIC），没有误判；Q3 并发 e2e 负载下 loopback
  RTT 偶尔到 11.4 ms 的抖动仍记录为已知边界，真实 LAN 未复现。
- **auto+BBR 路径**：Q4 在 r01（5.4，BBR）验证 `auto` 以
  `server_transport=Tcp auto_bbr=true` 运行，1 GiB WAN 95.5 MiB/s，
  与显式 TCP+BBR 的 98.9 在噪声范围内；探测和数据 socket BBR 设置无回归。
- **UDP 防火墙**：Q4 容器 NAT 验证：UDP 放行时显式 QUIC 192.4 MiB/s；
  UDP 阻断时 `auto` 10.5 s 后回退 TCP 并成功，显式 QUIC 10.3 s 后以
  退出码 4 失败、不回退。需要快速失败时仍建议显式 `--protocol tcp`。
- **流控窗口**：连接/stream 窗口和 socket buffer 需要实测，不能照搬 M8
  原型的 256 MiB。
- **协议 v2 破坏性变更**：当前无部署，接受；版本不匹配按退出码 9。

### 12.1 产品路径 QUIC 吞吐低于 TCP 的待分析项

Q5 结论（2026-12-13）：上述 1–3 项中，checkpoint 屏障已由默认值
16 MiB/100 ms 修复；产品 LAN 59.6→211.5、WAN 10 GiB 56.6→90.7、
老内核 53.4→108.7。P1 再把 QUIC 默认改为 8 MiB/inflight1，10 GiB
WAN 默认复验达到 101.2（TCP 的 91.8%），LAN 205.7，老内核 WAN auto
95.0 且 CPU 89–92%。剩余
分层原因主要是第 5/6 项（用户态 QUIC 栈/BBR）和第 4 项（单连接/RSS）。

2026-12-13 Q4 观测：1 GiB、10GE LAN、无 netem，产品 `--protocol quic`
中位数 64.5 MiB/s（55.2-65.2），TCP 1105.4 MiB/s（1090.1-1111.2）；
10 GiB WAN 新内核 QUIC 56.6 vs TCP+BBR 105.2，老内核 QUIC 53.4 vs
TCP+CUBIC 7.2（7.4×；Q0 原型 QUIC 106.3）。LAN `auto` 两端仍选 TCP。
该差距不是内核版本问题，而是
用户态 QUIC 路径与内核 TCP 路径的差异；Q4 不做调优，单列为后续专项。

分层原因（按当前证据排序）：

1. **阻塞适配器 + 单 runtime worker**：`quic.rs` 的 runtime 为
   `worker_threads(1)`，8 个 worker 每次 read/write 调用
   `Handle::block_on`；UDP 收发、ACK、定时器和窗口更新集中在一个
   runtime worker。实测 1 GiB LAN QUIC 客户端 CPU 仅 27%，loopback
   接收端 `pidstat` 峰值约 128% 单核，瓶颈更像接收端适配器/包处理。
   M8 的异步 quiche 原型 LAN 可达 202 MiB/s；Q0 的异步 quinn 原型
   loopback 156 MiB/s，均没有产品的 per-chunk ACK 和阻塞适配。
2. **16 MiB chunk > 8 MiB stream window**：每个 chunk 发送过程中必须
   等待窗口更新；Q2 loopback 的 4 MiB chunk 174.6 vs 16 MiB 110.2
   是直接线索。后续专项需要补 4/8/16 MiB 扫描。
3. **per-chunk ACK/checkpoint 屏障**：发送端每个 chunk 等接收端
   `fdatasync` + bitmap/meta 更新 + `ACK_COMMIT` 才释放 in-flight；
   相比 Q0 原型的无应用层 ACK，每秒只有 2/chunk in-flight 的节奏更
   容易被接收端 commit 抖动放大。
4. **单 QUIC 连接/单 UDP 五元组 vs 8 条 TCP 连接**：8 条 TCP 连接可
   分散到多个 RSS 队列/CPU；8 条 QUIC stream 共享一个 UDP socket、
   一套拥塞控制和一条 flow 的 RSS 归属，聚合吞吐不能按 stream 线性扩展。
5. **用户态逐包 TLS/包率/GSO/MTU**：TCP 数据面明文且可用 TSO/GSO/GRO；
   QUIC 每包 AEAD/头部保护。10GE 1 GiB/s 约需 90 万包/s，用户态每包
   开销、UDP GSO/GRO 是否启用、MTU 大小都会放大差距。
6. **QUIC BBR pacing/定时器**：quinn BBRv1 在用户态 pacing，低 RTT LAN
   下的定时器粒度和唤醒会影响利用率；但 Q0 同样用 quinn BBR，说明它
   不是 60 MiB/s 的主因，更多是 1-4 把效果吃掉。

固有层：内核 TCP 有 TSO/GSO/GRO、校验和/分段卸载、NAPI 批量收包和
多 socket 并行；M8 的 quiche 原型在同样 10GE LAN 上也只有 202 vs
TCP 1094（约 18%），说明即使没有产品 ACK/checkpoint，用户态 QUIC
仍有约 5 倍固有差距。产品 64.5 只有 M8 原型的约 32%，额外约 3 倍损失
来自产品路径。

补充：Q4 发送端 CPU 为 27-59%（LAN 27%，10 GiB 新内核 33.5%，老内核
59.2%），远未饱和，单纯增加核数不会线性提升带宽。多核只有在多 QUIC
连接/多 endpoint、`worker_threads > 1`、批量 `block_on`、UDP GSO/GRO
或 RPS 等并行化后才有收益；单 flow 的 RSS 归属和单 runtime worker 是
串行部分，Amdahl 限制明显。

后续专项验证顺序（不在 Q4 内改默认值）：

1. 4/8/16 MiB chunk × `--parallel` 1/8/16/32 扫描；若 4 MiB 明显提升，
   指向 stream window/chunk 绑定；若 parallel 无变化，指向单 flow/
   runtime worker。
2. 接收端 `perf record -g`/`perf stat`：`ring`、`quinn`、`memcpy`、
   `futex`、context-switch；对比 TCP。
3. `strace -c`/`perf trace` 统计 sendmsg/recvmsg 包率；`ethtool -k`
   看 GSO/GRO；`ss -u -m`、`nstat -az Udp*` 看丢包/缓冲；确认 MTU。
4. 同一 10GE 链路跑 Q0 `m9-quic` 异步原型作对照，量化产品层损失。
5. 多 QUIC 连接实验，确认单 flow/RSS 是否是硬限制。
6. 适配器批量化/多 worker A/B；有 profiling 依据后再改默认值。

### 12.2 Q5 剩余问题与优化优先级

| 优先级 | 方向 | 解决什么 | 预期 | 风险 | 状态 |
|---|---|---|---|---|---|
| P0 | checkpoint 默认 16 MiB/100 ms | 组提交屏障 | Q-G1 15×；Q-G2 53.8→82.2；LAN 3× | 已测无回退 | 已采用 |
| P1 | 8 MiB chunk + p8 + inflight1 | chunk 与 stream window 对齐、减少未提交堆积 | 默认复验 10 GiB 101.2（91.8%，Q-G2 通过）；LAN/WAN-old 无回退 | 仅 CLI，已做 QUIC 专属默认 | 已采用 |
| P1b | UDP buffer 32→64 MiB + rmem_max 128 MiB | 接收缓冲溢出与重传 | LAN 10 GiB 205→220；丢包 0；WAN 持平 | 需 sysctl；未设置时截断并告警 | 已采用 |
| P1c | 零拷贝 QUIC 写路径 | 每帧复制与首次触页 | 缺页 -93%，LAN 220→227，WAN 91.6→93.9% | 缓冲生命周期、池上限 | 已采用 |
| P2 | stream window 8→16 MiB、connection window 32→64 MiB | 减少窗口更新往返 | 原预期 +2–5%；P1 已过门槛，收益有限 | 改代码、内存/突发测试 | 暂缓；W1-0 未单独指向 stream window |
| P3 | `worker_threads > 1`、批量 `block_on` | 适配器开销 | <2–5% | 单连接状态机仍单任务 | W1-1 显示阻塞适配器 `block_on` 不是主因；不启动 |
| P4 | 多 QUIC 连接/多五元组/RSS | LAN 单连接 ~227 MiB/s、老内核 CPU | D1 3.7–3.9×；D2 产品 N=8 新内核接收端 921.6（10 GiB ~1070）、老内核接收端 500.7；老内核单连接线程约 16% | 协议/架构大改 | D2 完成（§13）；默认 1 连接 |
| P5 | 两级 ACK/批量提交 | 100GE 持久化与 ACK 解耦 | 架构级 | 协议/恢复语义 | 挂起；100G 前置，不阻塞 P6 |
| P6 | quinn BBRv1/BBRv2+ 选型 | 缩小与内核 BBR 差距 | 目标路径 +0–15%（估算） | 上游/回归/构建 | 主 A/B 完成（2026-12-15）：N=1/4/8 中 noq/s2n 均慢于 quinn 且 s2n N=8 失败，主门槛未通过；停止 P6，继续 quinn |

P0/P1 已采用。T1/T2 后 Q-G2 在默认 QUIC 参数下达到 93.9%，P2 不再
用于补门槛，只有明确收益目标时再做 A/B。P3 的数据不支持它能解决 Q-G2；
P4 的 D1 原型和 D2 产品集成已完成（§13）：D2 产品路径 10GE LAN N=8
新内核接收端 921.6 MiB/s（10 GiB 1069.6–1079.9），老内核 3.10
接收端 500.7（inflight 4 为 568.8）；老内核 1 Gbps N=4 103.0 MiB/s；
10G WAN 仍需 GSO/GRO/卸载和栈效率优化，默认仍为 1 连接。
W1-0 已完成（§12.6）：10G WAN 产品基线 N=16 为 325.3 MiB/s，接收端
锁/Futex 约 38.2%、UDP rcvbuf 错误约 1.06–1.18M。W1-1 完成
（§12.6）：接收端锁/Futex 主因是 musl malloc/free 锁竞争；分配器替换
在主 A/B 将 N=16 提升约 5–7%，未达 W1-2 门槛且通用回归存在回退/
CPU/RSS 代价，停止该方向；暂不产品化 GSO/GRO。W1-1 后 N=1/4/8 仍
约 140–204 MiB/s。P6（W2）主 A/B 完成（2026-12-15）：10G WAN
10 GiB N=1/4/8 下 quinn 中位数 122.1/281.8/343.0 MiB/s，noq 回退约
21–29%，s2n 回退约 20–31% 且 N=8 0/3 成功；主门槛未通过，停止 P6，
继续 quinn。P5 是 100G 的前置，P6 作为独立 A/B（§12.5），都暂不改
默认行为；P5 不构成 P6 的前置。历史结论仍保留：Q-G2 不允许通过调分母或改门槛制造“通过”。

### 12.3 外部产品与 100G WAN 参考

WDT（Meta 开源）是“多 TCP 连接 + 应用层分块”的代表：`num_ports` 个发送
线程，每个线程一条 TCP 连接，文件按 block 切分，接收端按 offset 写入；
应用层负责 checkpoint、断点续传、AES-GCM 加密和 zstd 压缩，可靠性和拥塞
控制交给内核 TCP。GridFTP、bbcp 也是并行 TCP 流路线。它们说明：连接级
并行 + 应用层 checkpoint 是高带宽广域传输的第一性手段，不必先自建可靠
UDP 层。

商业加速产品走另一条路：IBM Aspera FASP、Signiant、FileCatalyst 用
UDP 承载 + 私有可靠性/速率控制，主攻高 RTT、丢包链路；100G 靠多会话、
多核和专用优化。它们相对 CUBIC 的收益很大，但在干净链路上相对内核
BBR 没有同等优势，且 UDP 在部分企业防火墙/QoS 中会被限速或阻断。

开源 QUIC 实现（quinn、quiche、msquic、ngtcp2）都提供 GSO/GRO、
`sendmmsg`/`recvmmsg`、多连接和 pacing 优化；但单个 QUIC 连接仍是一个
状态机、一套拥塞控制、一条五元组，普通服务器单连接通常只有几 Gbps
量级。高吞吐部署靠多条连接分摊到多核，QUIC 的硬件卸载也远不如 TCP
成熟。

qsync 的 10GE LAN 5× 差距（227 vs 1121 MiB/s）因此不是 UDP 协议本身，
而是“单连接用户态 QUIC vs 多连接内核 TCP+卸载”：QUIC 在用户态逐包
AEAD/头部保护，缺少 TSO/GSO/GRO、校验和卸载和多队列 RSS；TCP 数据面
是 8 条连接、明文、内核批量收发。M8 的 quiche 单连接原型在同样 10GE
上也只有 202 vs 1094，说明约 5× 是单连接用户态 QUIC 的固有差距；T2
后产品 227 已高于 M8 原型，产品层损失基本消除，剩余是单连接上限。

100G WAN 的约束更硬：100 Gbps = 12.5 GB/s，100 ms RTT 的 BDP 为
1.25 GB，1500 B 包约 830 万包/s。单流单核不可能；需要 16–64 条 TCP
流（内核 BBR + `fq`）或 8–16 条 QUIC 连接，叠加 GSO/GRO、jumbo frame、
大窗口/大缓冲、RSS/RPS、加密/校验卸载、`io_uring`/NVMe 和批量
ACK/checkpoint。商业 UDP 加速靠多会话；QUIC 到 100G 也必须走同样的
多连接 + 卸载路线，单靠调参无解。

对 qsync 的参考价值：

- 多连接是 LAN/10G WAN 的第一优先级，不是 CC 调参；
- 应用层 chunk/checkpoint 与连接解耦，现有 bitmap/meta 可复用；
- 100G 还需要 P5 的两级 ACK/批量提交，多连接只是必要条件；
- QUIC 库/BBR 版本是第二优先级，不能替代上述两项。

### 12.4 多连接 QUIC 的参考价值与预期

连接级并行的设计含义：

1. 并行单位是 QUIC 连接，不是 stream，也不是 `worker_threads`。每条连接
   独立 UDP socket/五元组、endpoint、runtime 和 BBR 实例；stream 只做
   应用层多路复用。
2. chunk 调度仍由全局 `ChunkScheduler` 拉取式分配；stream 静态绑定连接，
   慢连接自然拿到更少 chunk，不需要中心负载均衡器。
3. 每连接缓冲区按总预算分摊。当前单 socket 请求 64 MiB，8 条连接就是
   512 MiB（内核翻倍后更多），必须改成总预算/连接数或自适应。
4. 控制协议需要报多个端口（v3），连接失败/重调度语义要单独定义。
5. 连接数按 CPU 核数、NIC 队列和 `--parallel` 决定，不做运行时自适应。

预期（工程估算，D1 原型实测前不作为承诺）：

| 场景 | 单连接现状 | 多连接预期 | 主要限制 |
|---|---|---|---|
| 10GE LAN | 227 MiB/s | 700–1100 MiB/s（3–5×） | 接收端核数、UDP 栈、内存带宽 |
| 10 Gbps WAN，100 ms/0.1% | 约 1–2 Gbps/连接（估算） | 400–800 MiB/s（3.4–6.7 Gbps） | 每连接 CPU、BBR 丢包响应、NIC |
| 1 Gbps 老内核 WAN | 110.4 MiB/s，CPU 89–92% | 吞吐不变；单核 CPU 目标 <70% | 链路已满，收益在 CPU 余量 |

聚合上限近似 `min(链路速率, N × 单连接速率, 可用核数 × 单核包处理速率)`。
按当前 quinn 单连接约 1–2 Gbps、N=4–8 估算，10GE LAN 有较大概率到
700–900 MiB/s，10G WAN 到 4–6 Gbps；10GE 线速不保证，100G 不在本专项
范围。D1 原型按 1/2/4/8/16 连接测吞吐、CPU、RSS、丢包和连接间
不均衡，结果如下。

D1 实测（2026-12-13）：10GE LAN N=8 为 635–664 MiB/s（3.7–3.9×）；
老内核 1 Gbps N=2–4 保持 link rate、单核 CPU 降到 33–62%；10G WAN
N=8 中位数 338.5，N=16 中位数 447.7 MiB/s，4–6 Gbps 未达。详见
[`m9-multi.md`](../experiments/reports/m9-multi.md)。

D2 产品路径（2026-12-14）：10GE LAN 老内核 3.10 接收端 N=1/2/4/8
为 186.5/343.7/474.4/500.7 MiB/s（N=8 + inflight 4 为 568.8，
256 MiB UDP 总预算为 517.0）；新内核 5.4 接收端为
227.1/380.1/657.1/921.6，10 GiB N=8 为 1069.6–1079.9（抽验 SHA 通过），
达到 700–1100 估算。接收端内核的 UDP 栈决定 LAN N=8 上限；UDP 预算
和产品 ACK/checkpoint 不是新内核接收端的主瓶颈。老内核 1 Gbps WAN
N=1/2/4 为 100.2/100.4/103.0 MiB/s，N=4 的单连接线程约 15–17.5%。
详见 [`m9-d2.md`](../experiments/reports/m9-d2.md)。

### 12.5 拥塞控制与 QUIC 库选型

quinn 0.11 提供 NewReno、CUBIC、BBR；BBR 是 v1，标记 Experimental，
默认 CUBIC；qsync 显式选择 `BbrConfig`。这是一个限制，但不是当前 5×
的主因：10GE LAN 差距来自单连接用户态包处理，1 Gbps WAN 已达到内核
TCP+BBR 的 93.9%。

内核侧同样如此：截至 2026 年初的公开资料，主线 Linux 只有 BBRv1；
BBRv2 从未进主线，BBRv3 仍以 out-of-tree/厂商内核为主（Google 的树
基于 6.13）。Rocky 9 的 5.14 内核提供的是 BBRv1，因此 qsync 对比的
“内核 TCP+BBR”不是 BBRv2/v3。

可选库：

| 库 | CC | 代价 | 结论 |
|---|---|---|---|
| quinn 0.11 | BBRv1（实验） | 纯 Rust、静态 musl 简单 | 当前选择 |
| quiche | BBR2/`Bbr2Gcongestion`（实验） | BoringSSL C/C++、API 重写 | 候选，不优先 |
| s2n-quic | BBRv2 | 默认 s2n-tls C、API 重写 | 候选，不优先 |
| noq/iroh | BBRv3 | quinn fork，项目较新 | 观察 |

BBRv2/v3 主要改善丢包响应、公平性和 ECN，不会减少每包用户态 CPU；
在低丢包、内核 BBRv1 可用的路径上，预期只有几个百分点到约 10% 的
提升，不足以单独成为换库理由。D1 的 10G WAN 对照中，现有 M8 quiche
BBRv2 单连接 10 GiB 65.4、1 GiB 71.0 MiB/s，低于 quinn BBRv1 的
96.3；两者实现不同，不是纯 CC A/B，但没有显示 BBRv2 单独解决
10G WAN 的迹象。若未来
目标路径的 A/B 显示 >10–15% 收益，
再在“quinn 自定义 CC”“quiche BBR2”“noq/iroh BBRv3”之间选；换库必须
保住静态 musl、单文件和现有控制协议。

决策：暂不更换 quinn；P6 作为独立 A/B，排在多连接和 W1（GSO/GRO/
10G WAN 栈效率）之后；P5 的批量 ACK 只在 100G 目标下启动，不阻塞
P6。BBRv2 不阻塞 §13 的多连接设计。

### 12.6 后续专项：W1 GSO/GRO 与 10G WAN 栈效率

状态：W1-0 完成（2026-12-14），W1-1 完成（2026-12-15），分配器替换
方向未达 W1-2 门槛并停止；P6（W2）主 A/B 完成（2026-12-15）且主门槛
未通过，P6 停止；未改产品代码/默认参数，继续 quinn。报告见
[W1-0 报告](../experiments/reports/m9-w1.md)、
[W1-1 报告](../experiments/reports/m9-w1-1.md)、
[P6 报告](../experiments/reports/m9-w2-p6.md)。统一优先级和筛选结论见
[roadmap.md](roadmap.md) §10。

**目标与边界**：回答 10G WAN 的当前瓶颈是用户态包处理、UDP 系统调用、
加密/校验、拷贝/调度还是拥塞控制；在证据明确后决定是否做 GSO/GRO、
批量收发、卸载或其他栈优化。10G WAN 仍是探索性专项，不承诺 10G 线速；
不改变默认 `--quic-connections 1` 和 `auto`；不替代 P6，也不启动 100G
的 P5。

**W1-0：先做 profiling，不改默认**

1. **基线**：用 v0.3.0 产品二进制测 10 Gbps netem、100 ms、0.1% 丢包、
   10 GiB、N=1/4/8/16（产品上限 16；N=32 仅原型参考），并补同条件
   TCP+BBR 对照。D1 原型没有 checkpoint/ACK，不能替代产品基线；现有
   10G WAN 接收端为老内核、缺少 UDP GRO，不能代表新内核接收端。
2. **指标**：吞吐、进程/线程 CPU、核数、包率、`sendmsg`/`recvmsg`
   调用率、`perf` 分解（quinn、AEAD/ring、memcpy、futex/调度、内核
   软中断）、UDP 丢包/接收缓冲错误、GSO/GRO/MTU 状态；必要时补
   TCP+TLS/kTLS 或隧道对照，用于判断加密成本。
3. **能力检查**：确认内核 UDP GSO/GRO 支持（老内核 3.10 不支持）以及
   quinn/quinn-udp 是否启用 GSO/GRO/批量收发；先确认测试环境能否同时
   覆盖两端 offload，否则结论只覆盖单向能力。
4. **产出**：一份基线/profiling 报告，明确占比最高的瓶颈和 go/no-go；
   在此之前不改产品代码和默认参数。

**W1-0 结果（2026-12-14）**：10G WAN、10 GiB、N=1/4/8/16 产品基线
141.2/202.6/195.6/325.3 MiB/s（N=16 约 2.7 Gbps，低于 D1 参考
447.7）；TCP+BBR（parallel 8，8 连接）188.4（发送端 CPU 16%、
接收端 69%）。N=16
接收端 CPU 534.6%，锁/Futex 约 38.2%、UDP rcvbuf 错误约 1.06–1.18M，
AEAD/ring+BLAKE3 约 7.6%；发送端 GSO 已生效（约 9.5 包/次 sendmsg），
接收端 3.10 无 UDP GRO。反向 N=16 为 312.2（265.5–359.0），老内核
发送端无 GSO 且 qdisc/netem/CPU 开销高。go/no-go：W1-1 优先验证接收端
阻塞适配器/读路径和 UDP 接收缓冲；暂不产品化 GSO/GRO，不改默认，不启动
P6/P5。

**W1-1：按 profiling 结果选一个方向**

- 包率/系统调用为主：评估 UDP GSO/GRO、`sendmmsg`/`recvmmsg`、
  批量收发或适配器批量化；W1-0 显示发送端 GSO 已生效，接收端 3.10
  无 UDP GRO，暂不作为首选；
- 加密/校验为主：评估 AEAD/校验卸载或更高效路径；W1-0 在 N=16 接收端
  仅约 7.6%，不是主因；
- 拷贝/调度为主：评估零拷贝、缓冲/池和 runtime 批处理；W1-0 指向接收
  端阻塞适配器/Futex 与读路径，建议优先；
- CC/pacing/丢包响应为主：不继续堆 GSO/GRO，转入 P6 独立 A/B；W1-0
  中 N=1/4/8 与 TCP+BBR 8 连接均停在约 140–200 MiB/s，保留为后续候选；
- 窗口或 worker 数为主：再评估 P2/P3，不单独启动；W1-0 已给 P3 适配器
  方向提供 profiling 依据，仅在 W1-1 中评估。

**W1-1 结果（2026-12-15）**：UDP 缓冲 64→256 MiB 使 N=16 rcvbuf
错误归零但吞吐仅 339.2→362.6 MiB/s；profiling 与计数器将接收端
锁/Futex 主因定位到 musl malloc/free 锁竞争，阻塞适配器 `block_on`
与 commit/state 锁次数不足以解释。分配观测约 15.2M alloc/dealloc、
约 2 次/收包；mimalloc/jemalloc 主 A/B 将 N=16 futex 降低约 94–97%、
接收端 CPU 约减半、吞吐提升约 5–7% 至 367–375 MiB/s，未达 W1-2
门槛 447.7 MiB/s；通用回归（30 case/60 run）中 10G WAN N=8 回退
7.8–9.6%，10GE LAN 正向 QUIC 提升 41–82%，TCP/1 Gbps WAN 无吞吐
收益且 CPU/RSS 上升。按 W1-2 停止分配器替换方向，未改产品代码、
默认值或 `auto`，未启动 P6/P5。详见
[W1-1 报告](../experiments/reports/m9-w1-1.md)。

**P6 结果（2026-12-15）**：见
[P6 报告](../experiments/reports/m9-w2-p6.md)。统一受控原型 harness
主 A/B 在 10G WAN 10 GiB N=1/4/8、repeat 3 交错下，quinn 0.11.12
BBRv1 中位数 122.1/281.8/343.0 MiB/s；noq 1.7.0 BBRv3 为
96.6/201.7/243.8（-20.9%/-28.4%/-28.9%）；s2n-quic 1.93.0 BBRv2
为 98.0/195.5 / N=8 0/3 成功（-19.8%/-30.6%，N=8 均为 barrier
超时），且 s2n 旧内核发送端存在 UDP GSO 不兼容。主门槛未通过，按停止
条件停止 P6，不运行回归矩阵，不更换 quinn，不改默认，不启动 P5。

**W1-2：门槛与停止条件**

- 10G WAN 10 GiB N=16（产品上限；原型 N=32 仅参考）相对 W1-0
  产品基线提升 ≥10–15%，且不低于 D1 参考 447.7 MiB/s；
- 10GE LAN 和 1 Gbps WAN 无回退，SHA/正确性通过；
- 探索目标 4–6 Gbps；达标才评估产品化，未达标则停止并记录；
- 不靠继续增加连接数或改默认值制造收益，不承诺 10G 线速。

**P6/P5 边界**：P6 依赖 W1 profiling 结果，不依赖 P5；P6 主 A/B
已于 2026-12-15 执行并因主门槛未通过而停止，继续 quinn。P5 只在
100G 目标明确或 checkpoint/ACK 被证明是瓶颈后启动（§12.2、§12.5）。

## 13. 多连接数据面设计（D2/D3 已完成）

状态：D0 草案（2026-12-13）；D1 原型完成（2026-12-13），结果见
[`m9-multi.md`](../experiments/reports/m9-multi.md)；D2 产品集成完成
（2026-12-14），结果见 [`m9-d2.md`](../experiments/reports/m9-d2.md)；
D3 发布验证完成（2026-12-14），结果见
[`m9-d3.md`](../experiments/reports/m9-d3.md)。对应 §12.2 的 P4。
默认仍为单连接，`auto` 策略不变。

### 13.1 目标与非目标

目标：

- 用 N 条独立 QUIC 连接替代“一条连接 × N 条 stream”，把用户态包处理、
  BBR pacing 和 UDP 接收分散到多核/RSS。
- 10GE LAN 显式 QUIC 提升到 700–1100 MiB/s；老内核 1 Gbps WAN 降低
  单核 CPU；为 10G WAN 提供可扩展路径。
- 复用 56 B 帧、AUTH、ACK_COMMIT、checkpoint、bitmap、meta 和续传语义。
- 默认 `--quic-connections 1`，不改变现有行为和 `auto` 选择。

非目标：

- 不把 LAN/新内核默认传输改为 QUIC；`auto` 在 BBR 可用时仍选 TCP。
- 不追求 100G 线速；100G 需要 P5 两级 ACK/批量提交。
- 不做运行时自适应连接数、自动重连或传输中途切换。
- 不在首版做单连接故障后的降级重调度；首版 fail-fast，重跑续传。
- 不更换 quinn、不引入 BBRv2；CC 选型见 §12.5。

### 13.2 CLI 与约束

新增 `--quic-connections <1-16>`，默认 1，仅对 QUIC 生效：

- `--parallel` 仍是总 stream 数；要求 `--quic-connections <= --parallel`，
  否则报参数错误。
- `--port-range` 必须至少包含 N 个可用 UDP 端口；不足时报参数错误。
- client 把 N 传给远端 `qsync server`；server 绑定 N 个 UDP socket。
- `auto` 使用用户配置的 N，但 BBR 可用时仍选 TCP；不做自动调参。

### 13.3 控制协议 v3

`PROTOCOL_VERSION = 3`，不做 v2 兼容；版本不匹配按退出码 9。

```json
{
  "type": "ready",
  "protocol": 3,
  "token": "<64 hex>",
  "tcp_port": 41000,
  "quic": {
    "ports": [41000, 41001],
    "cert_hash": "<64 hex>",
    "connections": 2
  }
}
```

- `quic` 模式：`tcp_port` 为 null，`ports` 长度为 N；`both` 模式两者都有。
- 所有连接使用同一张一次性证书和同一 `cert_hash`；ALPN 仍为 `qsync/1`。
- client 先发送 `file_info{transport:"quic"}`，收到 `config` 后建立全部
  N 条连接并完成证书 pin；全部成功后才开始数据面。
- `auto` 的探测连接复用为第 1 条连接；收到 `config` 后补建其余 N-1 条。
  探测失败且尚未发送 `file_info` 时允许回退 TCP；`config` 之后补建失败
  直接以退出码 4 失败，不再回退。显式 `quic` 没有回退。
- `file_info`、`config`、`finish`、`result` 字段不变。

### 13.4 连接分片与调度

- `QuicSession` 持有 N 个 `QuicShard`；每个 shard = 一个 UDP socket/
  五元组 + 一个 quinn endpoint + 一个 `worker_threads(1)` runtime +
  一条 connection + 若干 stream。
- stream 总数仍为 `--parallel`，按 `parallel / N` 均分；不能整除时前
  `parallel % N` 个 shard 各多一条。每条连接至少 1 条 stream。
- chunk 仍整块绑定一条 stream；`ChunkScheduler` 保持全局拉取式，worker
  完成一个 chunk 后再取下一个，慢连接自然少拿 chunk。
- `qsync-core` 不感知连接：`open_streams()`/`accept_streams()` 返回扁平
  的 `Vec<DataStream>`，`run_streams()` 不变；分片只在 `quic.rs` 内。
- 每连接独立 BBR；连接间共享同一瓶颈，D1 必须测公平性和连接间偏差。

### 13.5 server/client 流程

server：

1. 按 `--quic-connections N` 从 `--port-range` 绑定 N 个 UDP socket；
   生成一张证书；`ready.quic.ports` 报 N 个端口。
2. `quic` 模式在 `config` 后接受 N 条连接；`both` 模式先接受探测连接，
   收到 `file_info` 并发送 `config` 后，若选择 QUIC 则接受其余 N-1 条，
   选择 TCP 则关闭全部 QUIC 连接。
3. 每条连接接受 `ceil/floor` 条 stream，汇总为 `Vec<DataStream>` 交给
   `Receiver::run_streams()`。
4. 任何一条连接/stream 失败：关闭全部 shard，按现有错误码退出。

client：

1. 读取 `ready`，校验 `ports` 数量与 `--quic-connections` 一致。
2. 发送 `file_info`，收到 `config` 后逐条建立连接并完成证书 pin；`auto`
   复用探测连接，只补建 N-1 条。
3. 每条连接打开分配的 stream 数，汇总后进入现有 sender worker。
4. 任何一条连接失败：取消全部 worker，退出码 4/6；重跑按 bitmap 续传。

### 13.6 流控、缓冲与内存

- 每连接连接窗口 32 MiB、stream 窗口 8 MiB；聚合窗口随 N 增长，但
  chunk in-flight 总数仍由 `--inflight-chunks` 控制，不按 N 放大。
- UDP 缓冲改为总预算：新增 `--quic-udp-buffer`（总预算，默认 64 MiB），
  每 socket 请求 `总预算 / N`，下限 4 MiB；N=1 时与当前 64 MiB 等价。
  提高总预算时仍需 `net.core.rmem_max`/`wmem_max` 足够，否则截断并告警。
- QUIC 缓冲、runtime、stream 和连接对象都计入 `--memory-limit` 预算；
  `resource.rs` 的 required 计算按 N 累加，不能沿用单连接常量。
- 不在首版做 NUMA/CPU 亲和；先依赖不同五元组的 RSS 和独立 runtime，
  D1 若显示核间迁移明显，再评估绑核（不新增运行时自适应）。

### 13.7 失败与恢复

首版采用 fail-fast：

- 任意连接握手失败、idle timeout、stream 错误或帧校验失败，终止整个
  传输，退出码 4 或 6；不尝试在剩余连接上继续。
- 理由：保持现有“无传输中途切换”语义，避免未提交 chunk 跨连接重调度
  与 ACK/bitmap 竞态；多连接提高故障概率，但重跑续传已覆盖恢复。
- 证书/TLS 错误不降级；`auto` 只在 `file_info` 前允许回退 TCP。
- `.meta` 仍不记录 transport 和连接数；TCP↔QUIC、N↔1 均可续传。
- 后续若数据证明单连接故障是主要风险，再单独设计“存活连接继续 +
  未提交 chunk 重调度”，不纳入首版。

### 13.8 代码结构

- `qsync-core`：不变；`DataStream`、`send_streams()`、`run_streams()`
  继续以扁平 stream 集合工作。
- `crates/qsync/src/quic.rs`：
  - 新增 `QuicSession { shards: Vec<QuicShard> }`；
  - `QuicShard` 持有一个 runtime、endpoint、connection 和 stream 列表；
  - `connect_all()`/`accept_all()` 负责 N 条连接和证书 pin；
  - `open_streams()`/`accept_streams()` 按 shard 分配并扁平化返回。
- `crates/qsync-core/src/protocol/control.rs`：`ready.quic` 改为 `ports`
  数组；`PROTOCOL_VERSION` 升 3。
- `crates/qsync/src/cli.rs`：新增 `--quic-connections` 和
  `--quic-udp-buffer`；校验 port-range。
- `crates/qsync-core/src/resource.rs`：按 N 计算 QUIC 缓冲预算。
- server/client 控制流按 §13.5 接线；TCP 路径不变。

### 13.9 阶段与验收

D0（本草案，2026-12-13）：设计、协议、门槛；不改生产代码。

D1（原型，已完成 2026-12-13）：

- 在 `prototypes` 的 `m9` feature 实现 `m9-multi`，N=1/2/4/8/16；
  10GE LAN、1 Gbps WAN（100 ms/0.1%）、10 Gbps WAN netem；
- 记录吞吐、发送/接收 CPU、RSS、UDP 丢包、连接间偏差、包率；
- 不进入生产代码。

D1 门槛（全部满足才进 D2）：

- D-G1：10GE LAN，原型 N=4 相对 N=1 ≥2×；产品路径目标 500–1100 MiB/s，
  由 D2 复测；
- D-G2：老内核 1 Gbps WAN，N=2–4 吞吐 ≥ N=1 的 95%，单核 CPU 峰值
  从 89–92% 降到 <70%；
- D-G3：10 Gbps WAN，N=8 ≥400 MiB/s（3.4 Gbps），丢包不高于 N=1；
- D-G4：N=1 与现版本吞吐/CPU/内存在噪声范围内，TCP 路径无回归；
- D-G5：D1 验证 loopback SHA；kill -9 和 TCP↔QUIC 交叉续传在 D2
  产品路径验证。

D1 结果（2026-12-13，详见报告）：

- 10GE LAN：N=1 171.2；N=4 443.3（2.59×）；N=8 635–664（3.7–3.9×）；
  N=16 618.6，server 14.5 核。D-G1 原型门槛通过（2.59×）；N=4 绝对值
  443 低于产品 500 目标，待 D2 复测。
- 老内核 1 Gbps WAN：N=1 98.4/108.1；N=2 103.5、N=4 104.4/112.4；
  单连接 CPU 峰值从 85–87% 降到 33–62%。D-G2 通过。
- 10 Gbps WAN：N=8 三次 324.0–343.6，中位数 338.5（低于 400）；N=16
  三次 426.0–455.8，中位数 447.7 MiB/s（约 3.6 Gbps）；N=32 447.2、
  server 22.1 核，没有继续提升。D-G3 在 N=8 不通过；N=16/32 过 400，
  但 4–6 Gbps 目标未达。N=32 只作上限验证，不改变产品 1–16 范围；
  N=32 说明服务端用户态包处理已饱和；现有
  M8 quiche BBRv2 单连接 10 GiB 65.4、1 GiB 71.0 MiB/s，也低于
  quinn 的 96.3（两者实现不同，不是受控 CC A/B），未见 BBRv2 单独
  解决 10G WAN 的迹象。
- 32 vs 64 MiB UDP buffer 无稳定收益；所有有效行 SHA 通过。

D2（产品集成，已完成 2026-12-14）：

- 实现 §13.3–§13.8：协议 v3、`--quic-connections`、`--quic-udp-buffer`、
  `QuicSession`/`QuicShard`、按 N 的资源预算和 fail-fast；默认 1 连接。
- e2e 覆盖 N=1/2/4/8、端口段、SHA、已有状态续传；手工验证 QUIC N=4
  kill -9 后重跑续传和 SHA。
- 10GE LAN 老内核 3.10 接收端：N=1 186.5、N=2 343.7、N=4 474.4、
  N=8 500.7 MiB/s；N=8 inflight 4 为 568.8，256 MiB UDP 总预算为
  517.0；TCP+BBR 1114.0。
- 10GE LAN 新内核 5.4 接收端：N=1/2/4/8 为 227.1/380.1/657.1/921.6，
  10 GiB N=8 为 1069.6–1079.9（抽验 SHA 通过），达到 700–1100 目标。
- 老内核 1 Gbps WAN：N=1/2/4 为 100.2/100.4/103.0 MiB/s，保持链路
  速率；N=4 的 4 条 `qsync-quic` 线程各约 15–17.5%。
- LAN N=8 的上限由接收端内核 UDP 栈决定；新内核接收端不再是产品
  ACK/checkpoint 瓶颈，老内核 3.10 接收端限制在约 500–570。
- 10 Gbps WAN 暂不作为产品承诺；D1 的 N=32/BBRv2 结论不变。

D3（发布验证，已完成 2026-12-14）：

- 产品路径 10GE LAN 正向（3.10 接收端）：1 GiB N=1/2/4/8 为
  212.0/332.9/463.9/519.0，10 GiB 为 226.9/370.3/489.6/536.9；
  N=8 + inflight4 为 588.2，256 MiB UDP 总预算为 538.8。
- 10GE LAN 反向（5.4 接收端）：1 GiB 为 221.5/382.2/653.5/922.4，
  10 GiB 为 224.2/405.0/761.8/1076.0；达到 700–1100 目标。
- 老内核 1 Gbps WAN：1 GiB N=1/2/4 为 99.1/99.9/101.0，单连接线程
  74.5/49.7/35.0%；10 GiB 为 109.8/109.0/104.2，N=4 为 N=1 的
  94.9%，是唯一低于 95% 的边界项。
- D-G1 通过；D-G2 1 GiB 通过，10 GiB N=4 边界未达。场景化建议：
  10GE LAN 新内核接收端 N=8（10 GiB 1076），老内核 3.10 接收端
  N=4–8（约 464–537，inflight4 588）；老内核 1 Gbps 1 GiB 可用
  N=2–4，10 GiB 保守取 N=2（N=2 99.3%）。
- `auto` 回归正确：BBR 可用和低 RTT 选 TCP，高 RTT 选 QUIC；不自动
  调 N，也不因多连接改变 LAN 选 TCP。D2 的 500–569 只作参考，D3
  已独立复测。

停止条件：D-G1 不足 2×，或 D-G2 没有 CPU 收益，停止产品化，保留设计
记录。D1 期间 P5（100G 批量 ACK）和 P6（BBR 选型）仅作并行评估，
不阻塞多连接原型；v0.3.0 后的排序见 §12.6。

### 13.10 风险

- 内存：N × UDP 缓冲和 N 个 runtime/连接对象；必须按总预算分摊。
- RSS 不保证：不同五元组通常能分散，但网卡哈希、容器 veth 和软中断
  可能把包集中到少数核；D1 记录 `/proc/interrupts` 和每核 CPU。
- 公平性：N 条 BBRv1 流可能比单流更激进，与 CUBIC 共存时需测；
  必要时限制 N 或每连接 pacing。
- 连接数拐点：10GE LAN N=8 后 server 约 6.5–7 核，N=16 升到 14.5 核
  且吞吐下降；不能假设越多越好，按场景选 N。
- 10G WAN：BBRv1 每流在 100 ms/0.1% 下约 28–30 MiB/s，N=16 约
  3.6 Gbps；N=32 仍是 447.2 MiB/s、server 22.1 核，说明服务端用户态
  包处理已饱和。现有 quiche BBRv2 单连接也没有更快（10 GiB 65.4、
  1 GiB 71.0 vs quinn 96.3，非受控 A/B）；4–6 Gbps 需要 GSO/GRO、
  加密/校验卸载和更高效的用户态栈，不能只靠加连接或换 CC。
- 连接建立：N 次 TLS 握手增加启动时间和失败概率；`auto` 只在
  `file_info` 前回退。
- 端口段：N 个 UDP 端口要同时放行；端口段不足直接报参数错误。
- 协议 v3：破坏性变更，无旧版兼容；发布说明必须写清。
- 首版 fail-fast：单连接故障终止整个传输；这是已知取舍，不是遗漏。

## 14. 决策记录

- **2026-12-12**：QUIC 数据面定位为老内核/无 BBR 发送端的条件化 WAN 路径；
  新内核和 LAN 继续 TCP+BBR。
- **2026-12-12**：server 使用 `--transport tcp|quic|both`；client 使用
  `--protocol tcp|quic|auto`；不做旧/新兼容。
- **2026-12-12**：`auto` 在启动 server 前探测本机 BBR；可用走 TCP，不可用
  启动 both；both 下用 QUIC 握手 RTT（≥10 ms 或握手丢包）选择 QUIC。
- **2026-12-12**：控制协议升 v2；`ready` 报告 `tcp_port`/`quic`，
  `file_info` 带 `transport`；删除按需协商消息。
- **2026-12-12**：数据面映射为一条 QUIC 连接 × N 条双向 stream，stream
  等价原 TCP 连接，整 chunk 绑定，帧/AUTH/ACK/checkpoint 不变。
- **2026-12-12**：TLS 使用每次启动的临时自签证书，BLAKE3 指纹经 SSH 下发
  并 pin；ALPN `qsync/1`；不做 0-RTT/迁移。
- **2026-12-12**：技术栈选 quinn 0.11（BBRv1）+ rustls/ring + rcgen；
  Q0 验证不通过则停止或重新评估。
- **2026-12-12**：Q0 通过。静态 musl 在 3.10 运行；老内核 10 GiB
  QUIC+BBR 106.3 MiB/s vs TCP+CUBIC 7.5（14.18×）；新内核 10 GiB
  QUIC 为 TCP+BBR 的 82.6%（1 GiB 86.2%），未达 Q-G2 的 85% 目标，
  但不阻塞 M9——新内核 `auto` 仍选 TCP。继续 Q1；CPU 在 1 Gbps 附近
  接近单核，Q-G6 和 Q4 必须复核。
- **2026-12-12**：Q1 完成。`qsync-core` 引入 `DataStream`、
  `send_streams()`、`run_streams()`；sender/receiver worker 泛化为
  `Read + Write`，TCP adapter 保持现有行为；CLI、控制协议和用户可见
  行为不变。现有测试全部通过，新增非 TCP 通用传输测试和 TCP 吞吐回归
  检查。
- **2026-12-13**：Q2 完成。控制协议 v2；server `--transport
  tcp|quic|both`；client `--protocol tcp|quic`；`quic.rs` 用 quinn
  0.11 + 多线程 tokio runtime + `Handle::block_on` 做阻塞适配；证书
  BLAKE3 pin、ALPN `qsync/1`、显式 BBR。自动化覆盖 IPv4/IPv6
  loopback、blake3、已有 meta 续传和证书 pin 单测；手工验证 1 GiB
  loopback 和 kill -9 后 16 chunk 续传。`auto` 与 `both` 自动选择留到
  Q3。
- **2026-12-13**：Q3 完成。`--protocol` 默认 `auto`；本机 BBR 探测
  成功时以 `server --transport tcp` 启动并只在本进程数据 socket 设置
  BBR，失败时以 `both` 启动。`both` 下 server 先接受探测连接，client
  在 `file_info` 前握手；RTT ≥ 10 ms 或握手丢包选 QUIC，否则 TCP；
  超时/UDP 不可达回退 TCP，证书/TLS 错误不降级。选择规则、证书分类
  和 loopback 低 RTT 选 TCP 已自动化；netem 60 ms 手工验证选 QUIC 并
  完成传输，UDP 阻断验证回退和显式 quic 失败。测试内核无 BBR，
  auto+BBR 路径留 Q4。
- **2026-12-13**：Q4 完成。产品路径矩阵：老内核 10 GiB QUIC 53.4 vs
  TCP+CUBIC 7.2（7.4×，Q-G1 通过）；新内核 QUIC 56.6 vs TCP+BBR
  105.2（53.8%，Q-G2 未达 85%，非阻塞）；10GE LAN 两端 `auto` 选
  TCP；容器 NAT/UDP 回退和 loopback SHA/续传通过；Q-G6 满 1 Gbps 仍
  有风险。控制 SSH 增加 keepalive，修复慢速 10 GiB CUBIC 传输的空闲
  连接超时。v0.2.0 已于 2026-12-13 发布。产品 QUIC 慢于 TCP 的专项
  分析见 §12.1，不在 Q4 调优。

- **2026-12-13**：Q5 checkpoint 默认值改为 16 MiB/100 ms。Q-G1 通过
  （108.7 vs 7.9，13.8×）；Q-G2 同轮 82.2%，仍低于 85%，非阻塞；
  产品已追平 Q0 原型 82.6%。TCP tmpfs/磁盘和 QUIC 磁盘无回退。
- **2026-12-13**：采用 P1，把 QUIC 默认 chunk/inflight 设为 8 MiB/1
  （仅在用户未显式指定且 transport 为 QUIC 时生效，TCP 默认不变）。
  默认值复验 10 GiB QUIC 101.2 vs TCP+BBR 110.3（91.8%），Q-G2
  通过；LAN 205.7、老内核 WAN auto 95.0 且 CPU 89–92%，无回退。
- **2026-12-13**：采用 T1，QUIC UDP socket buffer 请求 32→64 MiB
  （内核翻倍 128 MiB），部署建议 rmem_max/wmem_max ≥64 MiB。10GE LAN
  10 GiB 218–222、`RcvbufErrors` 归零；WAN 10 GiB 101.3（91.6%）
  持平。
- **2026-12-13**：采用 T2，QUIC 数据帧零拷贝写路径（`write_chunk` +
  `Bytes::from_owner` 池化缓冲）。10GE LAN 227.3、缺页 -93%；WAN
  10 GiB 交替 103.3 vs TCP 110.0（93.9%）；老内核 110.4。TCP 不变。
  P2/P3 暂不启动。
- **2026-12-13**：多连接 QUIC 数据面设计启动（§13，草案）。
  默认 `--quic-connections 1`，`auto` 策略不变；先做 D1 原型
  （N=1/2/4/8），D-G1/D-G2 达标才进产品。记录 WDT/商业 UDP 加速/
  100G WAN 参考（§12.3）、多连接预期（§12.4）和 BBRv2/库选型
  （§12.5）；暂不更换 quinn。
- **2026-12-13**：多连接 D1 原型完成（§13.9）。10GE LAN N=8 为
  635–664 MiB/s（3.7–3.9×）；老内核 1 Gbps N=2–4 保持 link rate、
  单核 CPU 降到 33–62%；10G WAN N=8 中位数 338.5，N=16 中位数
  447.7 MiB/s，4–6 Gbps 未达。D2 优先 10GE LAN/1 Gbps 老内核；
  10G WAN 继续 BBRv2/32 连接 A/B。详见
  [D1 报告](../experiments/reports/m9-multi.md)。
- **2026-12-14**：多连接 D2 产品集成完成（§13.9）。协议 v3；
  `--quic-connections` 默认 1，`--quic-udp-buffer` 总预算默认 64 MiB；
  `QuicSession`/`QuicShard` 每连接独立 runtime/endpoint/socket，
  共享证书和 frame pool；fail-fast。产品路径 10GE LAN N=8 在新内核
  接收端 921.6 MiB/s（10 GiB 1069.6–1079.9），老内核 3.10 接收端
  500.7（inflight 4 为 568.8）；老内核 1 Gbps N=4 103.0、单连接
  线程约 16%；默认和 `auto` 策略不变。详见
  [D2 报告](../experiments/reports/m9-d2.md)。
- **2026-12-14**：多连接 D3 发布验证完成（§13.9）。D-G1 通过；
  D-G2 1 GiB 通过，10 GiB N=4 94.9% 为唯一边界。10GE LAN 新内核
  接收端 10 GiB N=8 1076.0；老内核 3.10 接收端 519–537（inflight 4
  588）；老内核 1 Gbps 10 GiB 推荐 N=2。默认 1 连接和 `auto` 不变。
  详见 [D3 报告](../experiments/reports/m9-d3.md)。
- **2026-12-14**：v0.3.0 后后续工作排序：先启动 W1（10G WAN
  profiling，§12.6），P6 作为 W1 之后的独立 A/B，P5 等 100G 目标
  明确后再做；P5 不阻塞 P6。默认连接数和 `auto` 不变，10G WAN 仍不
  作为产品承诺。详见 [roadmap.md](roadmap.md) §10。
- **2026-12-14**：W1-0 完成（§12.6）。v0.3.0 10G WAN 10 GiB 产品基线
  QUIC N=1/4/8/16 为 141.2/202.6/195.6/325.3 MiB/s，TCP+BBR（8 连接）
  188.4；N=16 接收端锁/Futex 约 38.2%、UDP rcvbuf 错误约 1.06–1.18M，
  AEAD+BLAKE3 约 7.6%；发送端 GSO 已生效，接收端 3.10 无 UDP GRO。
  go/no-go：W1-1 优先接收端阻塞适配器/读路径与 UDP 接收缓冲；暂不
  产品化 GSO/GRO，不改默认，不启动 P6/P5。详见
  [W1-0 报告](../experiments/reports/m9-w1.md)。
- **2026-12-15**：W1-1 完成（§12.6）。UDP 缓冲、profiling/归因、分配
  观测、mimalloc/jemalloc 主 A/B 与通用回归完成：接收端锁/Futex 主因
  是 musl malloc/free 锁竞争；分配器主 A/B 将 N=16 提升约 5–7% 至
  367–375 MiB/s，未达 W1-2 门槛 447.7 MiB/s；通用回归中 10G WAN
  N=8 回退 7.8–9.6%，10GE LAN 正向 QUIC 提升 41–82%，TCP/1 Gbps
  WAN 无吞吐收益且 CPU/RSS 上升。停止分配器替换方向，不改产品代码、
  默认值或 `auto`；当时 P6/P5 未启动（P6 主 A/B 见下一条）。详见
  [W1-1 报告](../experiments/reports/m9-w1-1.md)。
- **2026-12-15**：P6（W2）主 A/B 完成并停止（§12.6）。统一原型
  harness 10G WAN 10 GiB N=1/4/8 下 quinn BBRv1 中位数
  122.1/281.8/343.0 MiB/s；noq BBRv3 为 96.6/201.7/243.8
  （-20.9%/-28.4%/-28.9%）；s2n BBRv2 为 98.0/195.5 / N=8 0/3 成功
  （-19.8%/-30.6%，N=8 均为 barrier 超时），且 s2n 旧内核发送端
  UDP GSO 不兼容。主门槛未通过，停止 P6，不运行回归矩阵、继续 quinn、
  不改默认、不启动 P5。详见
  [P6 报告](../experiments/reports/m9-w2-p6.md)。
- **2026-12-16**：高带宽测试计划 10GE 阶段完成（v0.3.0 发布二进制、
  10 GiB 非周期随机 tmpfs 数据、一次性 `server --stdio`）：10GE LAN
  TCP+BBR/`auto` 正向 1121.1/1121.3、反向 1115.1/1114.9 MiB/s，
  QUIC N=1 216.5/229.0 MiB/s；10G WAN 正向 6 条件（100/200 ms ×
  0.01/0.1/1%，netem 10gbit）TCP 203.4/188.2/128.4/97.4/86.0/56.6、
  QUIC N=1 169.0/141.6/110.1/97.7/80.0/62.9 MiB/s；`auto` 在新内核
  发送端全选 TCP+BBR。全部 72 次正式测量 SHA-256 通过、UDP 错误 0；
  未改代码或默认值。WAN 反向/老内核 CUBIC 与 10GE 扩展扫描后由
  2026-12-25/26 v0.9.0 混合内核补全矩阵覆盖（见下），200GE 待执行；
  50GE LAN 于 2026-12-18 完成，见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md)。详见
  [10GE 报告](../experiments/reports/m9-hb-10ge.md)。
- **2026-12-16**：常驻 server 与一次性 server 的 10GE 完整对照完成：
  常驻端使用 HEAD `9de8845` 静态 musl，按接收端/固定 transport 分组
  `--start`/`--stop` 并串行复用，完成 LAN 双向 + WAN 正向 6 条件；
  72/72 正式测量 `rc=0`、size/SHA-256 通过、UDP 错误 0。与一次性
  v0.3.0 结果相比，24 组中位数变化的中位数为 -0.06%（范围 -5.56%
  到 +1.48%），无系统性吞吐差异；完整队列约 3 小时 02 分，与一次性
  两阶段活动耗时几乎相同。详见
  [常驻 server 对照报告](../experiments/reports/m9-hb-10ge-persistent.md)。
- **2026-12-18**：高带宽 50GE LAN 阶段完成（32 GiB tmpfs、常驻单
  server `--transport both` 串行复用、CPU 绑定 NIC 所在 NUMA、测试期
  bond `layer3+4`）。QUIC N=1 正向中位数 494.1 MiB/s、反向 420.7；
  正向扩展扫描 N=1/4/8/16 为 505.1/1695.4/2098.8/1916.1 MiB/s
  （P=32，N=8 为最优点）；N=16 接收端 `UdpRcvbufErrors` 约
  77k–88k、采样 CPU 约 757%，说明 64 MiB 总 UDP 缓冲预算和接收端
  CPU 是后续优化点。TCP 正向/反向中位数 3678.5/2182.6 MiB/s，仍未
  用满 50GE；50GE WAN 因软件 netem 初测未通过暂不启动。详见
  [50GE 报告](../experiments/reports/m9-hb-50ge.md)。
- **2026-12-21**：50GE netem 可行性 v2 和接收端可行性诊断完成。
  v2 用 UDP GSO 生成器验证 `netem delay 100ms loss 0.01% limit
  1000000 rate 50gbit` 在 qdisc 层可承载约 50Gbps（发送 51.6Gbps、
  qdisc 87 丢弃）；接收端诊断发现无 GRO/未均衡流时接收端在约
  42–44Gbps 饱和，源端口均衡流 + UDP GRO 下无 netem 基线达到
  47.0Gbps（约 48.4Gbps wire）、0–0.002% 丢包。txdiag 将原发送侧
  突发丢包定位为 A bond slave 叶子 `fq_codel` 的 CoDel AQM 丢弃
  （`drop_overlimit=0`/`drop_overmemory=0`；bigfq 增大缓冲无效，
  `target=50ms`/`interval=500ms` 或 `pfifo` 叶子可消除），A mlx5 TX
  驱动无丢弃；剩余为 netem 0.01% 的约 64KB GSO 聚合包（46 分段；
  低速率验证 506 分段=11×46）丢包和 B 端 NIC `rx_discards_phy`
  （0.014–0.019%，baseline 0.037–0.076%）。50GE WAN 正式矩阵暂不
  启动，待确认 GSO 丢包语义、正式矩阵叶子配置和 B PHY 丢弃处理。
  详见 [50GE 报告](../experiments/reports/m9-hb-50ge.md)。
- **2026-12-25/26**：10GE v0.9.0 混合内核补全矩阵完成（5.4.17 UEK/BBR
  与 3.10.0/CUBIC 两端，10 GiB tmpfs，一次性 `server --stdio` 默认参数；
  158 measured 全部 `rc=0`/size/SHA 通过，50 warmup `rc=0`/size 通过）。
  LAN 扫描
  QUIC N4/N8 正向 500.0/609.5、反向 701.1/1080.4 MiB/s（正向老内核
  接收端 `UdpRcvbufErrors` 2.58–3.52M，反向基本为 0）；WAN 反向
  （老内核发送端）`auto` 全条件选 QUIC（RTT 102/202 ms），`quic`/`auto`
  65.6–147.8 MiB/s；老内核 TCP+CUBIC 反向 0.01% 为 135.5/64.6，
  0.1%/1% 仅 8.4/1.8/5.6/1.0 MiB/s，1% 丢包下落后 QUIC 约 65–69 倍。
  未改产品代码/默认值；raw 见
  `experiments/results/m9-hb-10ge-v090-20261225/`，详见
  [10GE 报告](../experiments/reports/m9-hb-10ge.md) §10。
- **2026-12-26**：10GE v0.9.0 收尾验证完成（报告 §11）。常驻 server
  （`--transport both`、`--server-socket`，QUIC N=1）最小回归 11 measured
  + 11 warmup 全部通过：LAN/QUIC 正向 220.8、反向 221.8，WAN 正向
  D100/P01 140.8、WAN 反向 147.5 MiB/s，与一次性 server 差异
  -2.1%～+0.8%；同队列完成 `--data-path ssh`（165.1 MiB/s）、本机
  OpenSSH `ssh -N -D` 真实 SOCKS5 代理（162.7 MiB/s、kill -9 续传复用
  8 chunks）和接收端 iptables 端口段阻断/`auto` 回退/放行验证；未改
  产品代码/默认值，raw 见
  `experiments/results/m9-hb-10ge-v090-closing-20261226/`。

## 15. 参考

- [M8 QUIC 评估报告](../experiments/reports/m8-quic.md)
- [M9 Q0 quinn 栈验证报告](../experiments/reports/m9-q0.md)
- [M9 Q5 checkpoint 优化与剩余问题](../experiments/reports/m9-q5.md)
- [M9 D1 多连接原型报告](../experiments/reports/m9-multi.md)
- [M9 D2 多连接产品报告](../experiments/reports/m9-d2.md)
- [M9 D3 多连接发布验证报告](../experiments/reports/m9-d3.md)
- [M9 W1-0 10G WAN 基线 profiling 报告](../experiments/reports/m9-w1.md)
- [M9 W1-1 10G WAN 接收端缓冲、锁归因与分配器实验报告](../experiments/reports/m9-w1-1.md)
- [M9 W2/P6 QUIC 拥塞控制与库选型 A/B 报告](../experiments/reports/m9-w2-p6.md)
- [M9 高带宽 10GE 基线报告](../experiments/reports/m9-hb-10ge.md)
- [M9 高带宽 10GE 常驻 server 对照报告](../experiments/reports/m9-hb-10ge-persistent.md)
- [M9 高带宽 50GE 基线报告](../experiments/reports/m9-hb-50ge.md)
- [路线图](roadmap.md) §9、§10
- [v0.1 实现规格](v0.1-implementation-spec.md)
- quinn BBR 实现：<https://github.com/quinn-rs/quinn/tree/main/quinn-proto/src/congestion>
- quinn 0.11 features：<https://raw.githubusercontent.com/quinn-rs/quinn/quinn-0.11.12/quinn/Cargo.toml>
- rcgen 0.13 默认 ring：<https://docs.rs/crate/rcgen/0.13.1/source/Cargo.toml>
- WDT：<https://github.com/facebook/wdt>
- quiche BBRv2：<https://github.com/cloudflare/quiche/releases/tag/0.19.0>
- s2n-quic BBR：<https://docs.rs/s2n-quic-core/0.66.0/src/s2n_quic_core/recovery/bbr.rs.html>
- iroh/noq BBRv3：<https://www.iroh.computer/blog/iroh-0-97-0-custom-transports-and-noq>
- BBRv3 部署：<https://datatracker.ietf.org/meeting/119/materials/slides-119-ccwg-bbrv3-overview-and-google-deployment-00>
