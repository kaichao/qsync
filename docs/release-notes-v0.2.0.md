# qsync v0.2.0 发布说明

qsync v0.2.0 在 v0.1.1 基础上引入 M9 QUIC 数据面，并把默认数据面改为
`--protocol auto`。发送端能用内核 BBR 时继续走 TCP+BBR；不能启用 BBR 的
WAN 发送端可以选择或自动切换到 QUIC+BBR。

## 产物

| 文件 | 说明 |
|---|---|
| `qsync-v0.2.0-x86_64-unknown-linux-musl.tar.gz` | 静态链接二进制、许可证、第三方声明和文档 |
| `SHA256SUMS` | tarball 的 SHA-256 校验和 |

tarball 包含 `qsync`、`LICENSE-MIT`、`THIRD_PARTY_LICENSES.md`、`README.md`、
`docs/user-guide.md` 和本发布说明。静态二进制约 31.5 MB，压缩 tarball
约 7.5 MiB。

## 本版变更

- **QUIC 数据面**：quinn 0.11（BBR）、TLS 1.3、ALPN `qsync/1`、每次启动的
  临时自签证书和经 SSH 下发的 BLAKE3 指纹 pin。一条 QUIC 连接承载 N 条双向
  stream，复用现有 56 B 帧、AUTH、ACK 和续传语义。
- **控制协议 v2**：`ready` 报告 `tcp_port` 和 `quic{port,cert_hash}`，
  `file_info` 带 `transport`。发送端和接收端必须同时升级到 v0.2.0；旧版本
  无法互操作。
- **server `--transport tcp|quic|both`**：默认 `tcp`；`both` 同时提供 TCP 和
  QUIC，供 `auto` 探测。
- **client `--protocol auto|tcp|quic`**：默认 `auto`。发送端 BBR 探测成功时
  以 `--transport tcp` 启动并只在本进程数据 socket 设置 BBR；失败时启动
  `both`，在 `file_info` 前完成 QUIC 握手，RTT ≥ 10 ms 或握手丢包选 QUIC，
  否则 TCP。UDP 不可达或握手超时回退 TCP；证书/TLS 错误不降级。
- **诊断日志**：client 在 info 级别输出 `data transport selected`，记录请求
  协议、server transport、BBR 探测结果和最终数据面。
- **SSH keepalive**：控制 SSH 设置 `ServerAliveInterval=15` 和
  `ServerAliveCountMax=4`，避免慢速长传输（例如老内核 CUBIC 10 GiB）中
  空闲控制连接被 NAT/防火墙丢弃，导致数据完成后 `finish` 失败。
- **构建与许可证**：release/CI 安装 `musl-tools` 并显式使用 `musl-gcc`；
  CI 增加静态 musl 构建和 `NEEDED` 检查；发布包增加
  `THIRD_PARTY_LICENSES.md`，包含 quinn-proto BBR 代码的 BSD 声明。

## 安装

```bash
VERSION=v0.2.0
BASE=https://github.com/kaichao/qsync/releases/download/$VERSION
curl -LO "$BASE/qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
curl -LO "$BASE/SHA256SUMS"
sha256sum -c SHA256SUMS
tar -xzf "qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
install -m 0755 qsync /usr/local/bin/qsync
```

发送端和接收端必须使用同一版本。接收端无法写入 `/usr/local/bin` 时，把
二进制放到用户目录，并通过 `--remote-bin` 指定绝对路径。

## 快速开始

```bash
# 默认 auto：新内核走 TCP+BBR，无 BBR 的 WAN 发送端探测后选 QUIC 或 TCP
qsync send /data/source.bin user@node01:/data/dest.bin \
  --port-range 41000-41010 \
  --remote-bin /usr/local/bin/qsync

# 强制 QUIC（失败即失败，不回退 TCP）
qsync send /data/source.bin user@node01:/data/dest.bin \
  --protocol quic \
  --remote-bin /usr/local/bin/qsync
```

防火墙或 NAT 需要放行同一数据端口段的 TCP 和 UDP；显式 `--protocol tcp`
只需要 TCP，显式 `--protocol quic` 只需要 UDP。`auto` 在 UDP 被挡时会等待
握手超时（默认 10 秒）再回退 TCP；需要快速失败时使用显式 `--protocol tcp`。

## 安全边界

- QUIC 数据面使用 TLS 1.3 加密；证书指纹经 SSH 控制面下发并 pin。
- `auto` 可能选择或回退到明文 TCP。不可信网络需要强制加密时使用
  `--protocol quic`，或用 VPN/受控隧道承载整个连接。
- SSH 只保护控制面；TCP 数据连接的 token 也以明文传输。

## Q4/Q5 实测摘要

完整矩阵、NAT/防火墙和 loopback 结果见
[M9 Q4 报告](../experiments/reports/m9-q4.md) 和
[M9 Q5 报告](../experiments/reports/m9-q5.md)。

- 老内核发送端（3.10，无 BBR）1 Gbps/100 ms/0.1% 下 QUIC 明显高于
  TCP+CUBIC；Q5/P1 同二进制 10 GiB 为 108.6 vs 7.9 MiB/s（13.7×），Q-G1
  通过，SHA 一致。
- Q5 把 checkpoint 默认改为 16 MiB/100 ms，Q4 的组提交屏障修复后
  新内核 10 GiB QUIC 从 56.6 提升到 90.7 MiB/s（82.2%）。
- P1 把 QUIC 默认 chunk/inflight 设为 8 MiB/1（TCP 不变），10 GiB
  默认值复验 QUIC 101.2 vs TCP+BBR 110.3 MiB/s（91.8%），Q-G2 通过；
  LAN 205.7，老内核 WAN 95.0 且 CPU 89–92%。
- T1 把 QUIC UDP socket buffer 请求提高到 64 MiB（内核翻倍为
  128 MiB）。两端 `net.core.rmem_max`/`wmem_max` 提到 128 MiB 后，
  10GE LAN 10 GiB 为 218–222 MiB/s、`RcvbufErrors` 归零；WAN 10 GiB
  101.3 MiB/s（91.6%），无回退。
- T2 把 QUIC 数据帧改为零拷贝写路径（池化 `Bytes` + `write_chunk`）。
  10 GiB 首次触页从 281 万降到 21 万，10GE LAN 227.3 MiB/s；WAN
  交替 103.3 vs TCP+BBR 110.0 MiB/s（93.9%）。TCP 路径不变。
- 新内核 `auto` 保持 TCP+BBR；显式 `--protocol quic` 现在默认使用
  8 MiB chunk、inflight 1，显式传参仍优先。
- 1% 丢包 1 GiB：老内核 QUIC 51.0 vs TCP 1.7 MiB/s（30×）；新内核
  QUIC 52.8 vs TCP 82.2。突发丢包：新内核 QUIC 51.2 vs TCP 70.5；
  老内核 QUIC 47.7 vs TCP 1.2（40×）。
- LAN `auto` 在两端都选择 TCP；UDP 被防火墙阻断时 `auto` 回退 TCP，
  显式 QUIC 以退出码 4 失败。

## 支持平台与已知限制

- Linux x86_64，静态 musl 二进制；控制面使用外部 OpenSSH。
- 只传单个普通文件；不支持目录、多文件、压缩、去重、增量同步。
- 不支持自动重连、NAT 穿透、常驻 server、多传输复用或 `qsync receive`。
- 新内核显式 QUIC 在 T1/T2 后达到 TCP+BBR 的 93.9%（10 GiB），
  通过 Q-G2 85% 目标；绝对吞吐仍低于 TCP，`auto` 保持 TCP+BBR。
- 10GE LAN 上显式 QUIC 约 227 MiB/s，TCP 约 1121 MiB/s；LAN 的 `auto`
  选择 TCP，不要用显式 QUIC 跑高速 LAN。
- 老内核 1 Gbps 满速时 QUIC 发送端 CPU 余量不足，目标部署应低于 1 Gbps
  或先做 CPU/窗口调优。
- IPv6 双栈只在 loopback 自动化测试中验证；跨机 IPv6 路径、防火墙和 NAT
  场景尚未实测。
- 不做默认全文件校验；正确性依赖帧/chunk 校验和最终提交语义。
