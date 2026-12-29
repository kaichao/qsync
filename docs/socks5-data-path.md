# SOCKS5 TCP 数据通道设计与边界

- **状态**：核心实现与 fake SOCKS5 自动化测试完成（2026-12-15）；真实
  OpenSSH `ssh -N -D` 基础验证完成（2026-12-26，1 GiB 传输与 kill -9
  续传）；用户名/密码认证、远端代理、异常场景和独立代理性能基准待执行。
- **目标**：发送端无法直连接收端数据端口、但能访问外部 SOCKS5 代理时，
  通过 SOCKS5 TCP `CONNECT` 建立数据连接，不改变控制协议、帧格式和恢复
  语义。
- **非目标**：SOCKS5 `UDP ASSOCIATE`、QUIC/UDP 经 SOCKS5 转发、SOCKS4、
  HTTP CONNECT、代理进程生命周期管理、NAT 打洞、stdio 多路复用。

## 1. CLI 与路径选择

```text
--data-path socks5 --socks5 HOST:PORT
  [--socks5-user NAME --socks5-password PASSWORD]
```

| 参数 | 行为 |
|---|---|
| `--data-path socks5` | 强制 TCP 数据面，全部 `--parallel` 条数据连接经外部 SOCKS5 代理建立；不尝试直连，不探测 QUIC，不回退 SSH 隧道 |
| `--socks5 HOST:PORT` | 外部 SOCKS5 代理地址；`--data-path socks5` 时必填，支持 `host:port` 和 `[IPv6]:port` |
| `--socks5-user` / `--socks5-password` | 可选的 RFC 1929 用户名/密码认证；必须成对提供，长度 1～255 字节 |

约束：

- `--socks5`、`--socks5-user`、`--socks5-password` 只能和
  `--data-path socks5` 一起使用，否则为配置错误（退出码 2）。
- `--protocol quic --data-path socks5` 为配置错误（退出码 2）；SOCKS5
  `CONNECT` 只承载 TCP。`--data-path socks5` 下 `--protocol auto` 等价于
  强制 TCP，server 以 `--transport tcp` 启动，使用 TCP 默认 chunk/inflight。
- `--data-path auto` 的既有行为不变：先直连 TCP，零条直连连接成功时回退
  SSH TCP 隧道；不会自动改走 SOCKS5。

## 2. 连接流程

1. 发送端通过 SSH 启动一次性的 `qsync server --stdio --transport tcp`。
2. server 返回 `ready.tcp_port`。
3. 对每条 `--parallel` 数据连接，发送端连接 `--socks5` 指定代理，并执行
   SOCKS5 握手：方法协商（无认证和/或 RFC 1929 用户名密码）、`CONNECT`
   到目的 `connect_host:ready.tcp_port`，读取并校验应答。
4. 握手成功后返回 TCP 流，清除握手阶段的读写超时，设置 `TCP_NODELAY`，
   进入现有 TCP 发送状态机。
5. 发送完成、错误返回或提前取消时关闭数据连接；外部 SOCKS5 代理进程由
   用户/环境管理，qsync 不启动或回收它。

目标编码：

- 目的地 host 是 IPv4/IPv6 字面量时，分别使用 SOCKS5 `ATYP=IPv4/IPv6`；
  否则使用 `ATYP=DOMAIN`，由代理端解析域名。代理必须能解析并连接该目标。
- 每条数据连接都独立做一次 SOCKS5 `TCP CONNECT`；不发送额外探测连接，
  不影响 server 对 `parallel` 条连接的接受计数。
- `--connect-timeout` 约束单条连接的代理 TCP 建连和整个 SOCKS5 握手；
  握手完成后的数据传输使用原有 idle timeout 和传输超时。

## 3. 错误处理

- 代理不可达、连接被拒、握手超时、认证失败、SOCKS 应答错误（非 0 `REP`）
  或应答畸形均返回 `QsyncError::DataConnection`（退出码 4）。
- 错误文本包含 `SOCKS5 proxy`、代理地址、目标（连接失败时）和 SOCKS
  应答描述/代码；要求认证时提示使用 `--socks5-user`/`--socks5-password`。
- 部分连接已建立后失败会报告已建立数量；重跑命令按既有 `.part`/`.meta`
  机制续传。
- 代理不支持 `UDP ASSOCIATE` 不影响本实现；QUIC/UDP 不在支持范围。

## 4. 性能边界

TCP over SOCKS5 不改变 56 B 帧、BLAKE3、chunk、checkpoint 等 qsync 协议
开销，但会改变传输路径：

- 每条数据连接是两段 TCP 和用户态代理转发：发送端→代理、代理→接收端。
  数据多经过一次代理进程拷贝、调度和 socket 缓冲。
- 代理在本机 loopback 时额外传播延迟很小，但吞吐受代理线程模型、CPU、
  内存拷贝和出口 TCP 影响；每个连接都需要一次 SOCKS5 握手（本机可忽略，
  远端会增加往返）。
- 代理在远端或跨 WAN 时增加额外网络跳和独立拥塞控制段，端到端吞吐取决于
  两段路径和代理能力的最小值。
- 发送端 BBR 探测只控制非 loopback 的发送端→代理 socket（`auto` 且本机
  支持 BBR 时设置；loopback 代理跳过）；代理进程打开的出站 TCP 由其自身/
  宿主机的拥塞控制决定。
  若代理出口使用 CUBIC 且路径高延迟、有丢包，WAN 吞吐可能显著低于
  qsync 直连 BBR；代理本机或出口需要单独验证 BBR 和缓冲区配置。
- 共享代理的限速、连接数限制和单线程转发表不是 qsync 可控参数。200GE/
  100GE 线速目标不应依赖用户态 SOCKS5 转发；该路径定位为可达性/统一代理
  出口保底，而非默认高吞吐路径。

## 5. 安全边界

- SOCKS5 本身不加密。发送端到代理的 TCP 数据（包括协议 token 和文件内容）
  是明文；如果代理不在本机，需确保发送端到代理的链路可信，或在外层使用
  VPN/受控隧道。
- QUIC 的 TLS 不适用于本模式；需要端到端加密时应使用 `--protocol quic`
  （直连）或 `--data-path ssh`/VPN 等加密承载。
- `--socks5-password` 会出现在命令参数中，可能被本机进程列表看到；在共享
  主机上应限制进程可见性，或使用本机无认证代理/受控环境。
- 代理认证为可选能力；未提供认证时只协商无认证方式，代理要求认证会明确
  失败并给出参数提示。

## 6. 测试与验收状态

已完成：

- 单元测试：代理地址解析、IPv4/IPv6/domain 请求编码、无认证和用户名密码
  握手、认证失败、SOCKS 错误应答、畸形应答和握手超时。
- fake SOCKS5 e2e：真实二进制经 SOCKS5 传输、续传、认证代理、拒绝
  `quic+socks5`/缺少 `--socks5`、代理连接拒绝错误和进程清理；直连/SSH
  隧道既有测试不回归。
- 文档同步：用户指南、实现规格、路线图、AGENTS 和文档索引。
- 真实 SOCKS5 代理基础验证（2026-12-26，10GE 收尾，v0.9.0 发布二进制）：
  本机 OpenSSH `ssh -N -D 127.0.0.1:1080`（无认证，转发到接收端）
  1 GiB 传输 162.7 MiB/s、SHA-256 一致（日志 `data_path=Socks5`）；传输到
  24.4% 时 kill -9 发送端，重跑无 `--overwrite` 续传复用 8 chunks
  （128 MiB），166.8 MiB/s、SHA-256 一致、无 sidecar；代理停止、无残留进程。

待执行：

- 真实 SOCKS5 代理的用户名/密码认证、远端代理和代理异常（拒绝/超时/断连）
  场景；
- 10 GiB 传输、代理侧连接/超时配置和 10 GiB kill -9 续传验证；
- 直连、SSH 隧道和 SOCKS5 的吞吐/CPU/延迟对比基准（含独立代理实现），
  以及 BBR/出口 CUBIC 条件测试。
