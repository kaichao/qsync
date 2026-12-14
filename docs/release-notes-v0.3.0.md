# qsync v0.3.0 发布说明

qsync v0.3.0 在 v0.2.0 的基础上把多连接 QUIC 数据面带入产品路径。多连接
用于把用户态 QUIC 包处理分散到多条独立连接，改善 10GE LAN 吞吐和老内核
发送端的单连接 CPU 压力；默认仍为一条 QUIC 连接，`--protocol auto` 的选择
规则不变。

## 产物

| 文件 | 说明 |
|---|---|
| `qsync-v0.3.0-x86_64-unknown-linux-musl.tar.gz` | 静态链接二进制、许可证、第三方声明和文档 |
| `SHA256SUMS` | tarball 的 SHA-256 校验和 |

tarball 包含 `qsync`、`LICENSE-MIT`、`THIRD_PARTY_LICENSES.md`、`README.md`、
`docs/user-guide.md` 和本发布说明。

## 兼容性

- 控制协议升到 v3：`ready.quic` 改为
  `{ports, cert_hash, connections}`。v3 与 v0.2.0 的 v2 不兼容，发送端和
  接收端必须同时升级到 v0.3.0。
- `.meta` 不记录数据面类型或连接数，同一版本内可以跨 TCP/QUIC 和
  N↔1 续传。
- 默认 `--quic-connections 1`；`--protocol auto` 仍按发送端 BBR 探测和
  QUIC 握手 RTT/丢包选择，不自动提高连接数。

## 本版变更

- **多连接 QUIC**：`qsync send --quic-connections 1..16` 把用户态包处理
  分到 N 条独立 QUIC 连接；每条连接有独立 UDP socket、quinn endpoint、
  单 worker Tokio runtime 和 BBR 实例，所有连接共享证书和 frame pool。
  `--parallel` 仍是总 stream 数，要求 N ≤ `--parallel`。
- **UDP 缓冲总预算**：`--quic-udp-buffer` 默认 64 MiB，按连接均分，每
  socket 至少 4 MiB。需要更多接收缓冲时可显式提高，同时提高两端
  `net.core.rmem_max`/`wmem_max`。
- **端口段约束**：显式 N 条连接时，`--port-range` 必须至少包含 N 个 UDP
  端口，否则参数错误。
- **失败语义**：首版为 fail-fast；任一 QUIC 连接失败即终止传输，退出码
  4/6。重跑同一命令按 bitmap 续传，不自动重连。
- **默认行为不变**：单连接 QUIC、TCP 默认值、`auto` 策略和 v0.2.0 保持
  一致；N>1 只在显式 `--protocol quic` 下使用。

## D3 发布验证摘要

完整矩阵、原始数据和限制见
[M9 D3 报告](../experiments/reports/m9-d3.md)。所有矩阵行和故障最终文件
均通过 SHA-256 校验。

### 10GE LAN

| 方向/接收端 | N=1 | N=2 | N=4 | N=8 | TCP 基线 |
|---|---:|---:|---:|---:|---:|
| 正向 1 GiB，老内核 3.10 | 212.0 | 332.9 | 463.9 | 519.0 | 1111.9 |
| 正向 10 GiB，老内核 3.10 | 226.9 | 370.3 | 489.6 | 536.9 | 1121.2 |
| 反向 1 GiB，新内核 5.4 | 221.5 | 382.2 | 653.5 | 922.4 | 1052.9 |
| 反向 10 GiB，新内核 5.4 | 224.2 | 405.0 | 761.8 | 1076.0 | 1115.0 |

单位 MiB/s，表中为各单元格中位数。新内核接收端 10 GiB N=8 达到
1076.0 MiB/s；老内核 3.10 接收端受 UDP 栈限制，N=8 约 519–537，
`--inflight-chunks 4` 可到约 588。

### 老内核 1 Gbps WAN

| N | 1 GiB MiB/s | 10 GiB MiB/s | 10 GiB / N=1 | 单连接线程 CPU（1 GiB/10 GiB） |
|---:|---:|---:|---:|---:|
| 1 | 99.1 | 109.8 | 1.00× | 74.5% / 76.9% |
| 2 | 99.9 | 109.0 | 0.99× | 49.7% / 53.2% |
| 4 | 101.0 | 104.2 | 0.95× | 35.0% / 34.0% |

1 GiB 的 N=2–4 保持链路速率；10 GiB 的 N=4 为 N=1 的 94.9%，属于边界
未达。10 GiB WAN 的保守建议是 N=2；只有明确需要 CPU 余量并接受约 5%
吞吐损失时才用 N=4。

### `auto` 与恢复

- `auto` 回归：10GE LAN 正向和反向仍选 TCP，老内核 1 Gbps WAN 选 QUIC；
  没有因为多连接改变选择，也没有自动提高 N。
- 故障矩阵覆盖 sender/receiver `kill -9`、QUIC→TCP、TCP→QUIC、
  N=4→N=1 和 N=1→N=4；六种组合最终文件 SHA-256 均与源文件一致。

## 场景建议

- **10GE LAN，新内核接收端**：显式 QUIC 推荐
  `--quic-connections 8 --parallel 8`；10 GiB 实测 1076.0 MiB/s，达到
  700–1100 MiB/s 目标。
- **10GE LAN，老内核 3.10 接收端**：N=4/8 约 464/519 MiB/s，10 GiB 约
  490/537；不要按新内核的 700+ 目标要求它。
- **老内核 1 Gbps WAN**：1 GiB 用 N=2–4 均可保持链路速率；10 GiB 推荐
  N=2。
- **默认策略**：不显式指定时仍是一条 QUIC 连接；`auto` 在 BBR 可用的
  LAN/新内核选 TCP。多连接只用于显式 QUIC。

## 安装

```bash
VERSION=v0.3.0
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

# 10GE LAN 新内核接收端：显式 QUIC N=8；端口段需至少 8 个 UDP 端口
qsync send /data/source.bin user@node01:/data/dest.bin \
  --protocol quic --quic-connections 8 --parallel 8 \
  --port-range 41000-41010 \
  --remote-bin /usr/local/bin/qsync

# 老内核 1 Gbps WAN 10 GiB：N=2
qsync send /data/source.bin user@node01:/data/dest.bin \
  --protocol quic --quic-connections 2 \
  --port-range 41000-41010 \
  --remote-bin /usr/local/bin/qsync
```

防火墙或 NAT 需要放行同一数据端口段的 TCP 和 UDP；显式
`--protocol tcp` 只需要 TCP，显式 `--protocol quic` 只需要 UDP。
`--quic-connections N` 需要范围至少包含 N 个 UDP 端口。`auto` 在 UDP 被挡
时会等待握手超时（默认 10 秒）再回退 TCP；需要快速失败时使用显式
`--protocol tcp`。

## 安全边界

- QUIC 数据面使用 TLS 1.3 加密；每次启动生成临时自签证书，证书指纹经
  SSH 控制面下发并 pin。
- `auto` 可能选择或回退到明文 TCP。不可信网络需要强制加密时使用
  `--protocol quic`，或用 VPN/受控隧道承载整个连接。
- SSH 只保护控制面；TCP 数据连接的 token 也以明文传输。

## 支持平台与已知限制

- Linux x86_64，静态 musl 二进制；控制面使用外部 OpenSSH。
- 只传单个普通文件；不支持目录、多文件、压缩、去重、增量同步。
- 不支持自动重连、NAT 穿透、常驻 server、多传输复用或 `qsync receive`。
- 10G WAN 不在本版产品承诺内；D1 的 N=16/32 和 BBRv2 结论不变，后续
  方向是 GSO/GRO、卸载和更高效的用户态栈。
- 老内核 3.10 接收端的 UDP 栈是 10GE LAN 的上限；10 GiB 正向 N=8 的
  `UdpRcvbufErrors` 增量约 62 万，吞吐仍在 519–537 MiB/s。
- 多连接故障矩阵没有单独注入“只坏一条 QUIC 连接”的故障；receiver kill
  覆盖的是全部连接同时失败。单 shard fail-fast 仍按产品代码路径执行。
- IPv6 双栈只在 loopback 自动化测试中验证；跨机 IPv6 路径、防火墙和 NAT
  场景尚未实测。
- 不做默认全文件校验；正确性依赖帧/chunk 校验和最终提交语义。

## 验证与文档

- [M9 D3 发布验证报告](../experiments/reports/m9-d3.md)
- [M9 D2 产品集成报告](../experiments/reports/m9-d2.md)
- [用户指南](user-guide.md)
- [变更记录](../CHANGELOG.md)
