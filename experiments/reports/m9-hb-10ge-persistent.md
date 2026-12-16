# M9 高带宽 10GE 常驻 server 与一次性 server 对照报告

日期：2026-12-16（UTC）
状态：常驻 server 完整 10GE LAN + WAN 正向矩阵完成；与既有一次性 server
结果对照，未发现显著吞吐差异。未修改产品代码或默认参数。

- **Config**：`experiments/configs/m9-hb-10ge-persistent.json`（继承
  `m9-hb-10ge.json` 的全部用例、主机、接口、数据端口和默认参数，仅增加
  `server_mode=persistent`、常驻测试二进制路径和进程名；不新增部署细节）
- **Runner**：`experiments/scripts/run_m9_hb.py`（扩展支持 persistent 模式：
  按接收端和固定 transport 分组启动/停止常驻 server，`send
  --server-socket` 复用同一 server 会话，采集口径与一次性模式一致）
- **Raw results**：
  - 常驻烟测：`experiments/results/m9-hb-10ge-persistent-smoke-20261216T111348Z/`
  - 常驻完整矩阵：`experiments/results/m9-hb-10ge-persistent-20261216T141648Z/`
  - 一次性参照 LAN：`experiments/results/m9-hb-10ge-lan-20261216T055000Z/`
  - 一次性参照 WAN：`experiments/results/m9-hb-10ge-wan-20261216T102537Z/`
- **二进制**：
  - 常驻端：HEAD `9de8845` 静态 musl，SHA-256
    `b34bce221434e09a669dd98ce21cc7c8c34769bc42cc683a29398ad87d9fc0ef`
  - 一次性参照：v0.3.0 发布静态 musl，SHA-256
    `2f5d09fe8a40d5775792daf7abee2a2719fe5b868e3319fbeb8941507d7a6b72`
- **源文件 / 目标**：10 GiB 非周期 `/dev/urandom` 随机数据，源/目标均在
  `tmpfs`；1 GiB 只用于烟测
- **Host / kernel / CPU / NIC / disk**：两端 24 vCPU、10GE 直连；
  kernel 5.4.17（支持 BBR）与 kernel 3.10.0（仅 CUBIC）；MTU 1500；
  TSO/GSO/GRO 开启；环境快照和原始计数见 `env.json`

## 1. 结论摘要

- **常驻 server 与一次性 server 的吞吐无系统性差异**。逐 `(case, protocol)`
  共 24 组中位数比较（persistent 相对一次性）：
  - 全部 cell 中位数变化的**中位数为 -0.06%**，范围 **-5.56% 到 +1.48%**；
  - TCP：中位数 **+0.06%**（-0.53% 到 +0.93%）；
  - `auto`：中位数 **-0.09%**（-0.35% 到 +1.23%）；
  - QUIC：中位数 **-0.55%**（-5.56% 到 +1.48%）。
  - 最大负向点 `200 ms / 1%` QUIC 为 59.4 vs 62.9 MiB/s（-5.56%），
    一次性参照的三次范围为 59.2–63.9，常驻为 59.4–59.7，仍在重复测量
    波动量级；LAN 反向 QUIC 为 221.9 vs 229.0（-3.10%），范围有重叠。
- **功能与正确性全部通过**：完整矩阵 72/72 正式测量 `rc=0`、目标大小和
  SHA-256 精确一致；无失败、无超时、无 UDP 错误；`auto` 选择与一次性
  参照一致（新内核端全部选择 TCP+BBR，老内核端 LAN 探测 RTT 2.34 ms 后
  选择 TCP）。
- **常驻 server 连续会话复用正常**：按固定 `--transport` 分组后，常驻
  server 在单个进程中连续服务多组串行会话（最大一组 56 个会话，含
  warm-up/正式测量），同一端口范围在会话间立即复用；`--stop` 后控制
  socket 均被删除，无残留进程。
- **总耗时与一次性几乎相同**：常驻完整队列（LAN 双向 + WAN 正向，共
  24 warm-up + 72 正式测量）从开始到结束约 **3 小时 01 分 55 秒**；
  一次性两阶段活动耗时合计约 **3 小时 02 分 07 秒**（不含链路基线和
  分阶段启动间隔），两者相差约 12 秒。常驻的每会话 endpoint 开销相对
  10 GiB 传输可忽略。
- 未修改产品代码、默认值或 `auto` 策略。

## 2. 方法

### 2.1 常驻模式执行方式

- 配置 `server_mode=persistent`；runner 按 `(receiver, transport)` 分组，
  `transport` 由协议和发送端 BBR 能力决定：
  - 显式 `tcp` → 常驻 server `--transport tcp`；
  - 显式 `quic` → `--transport quic`；
  - `auto`：发送端支持 BBR 时 `--transport tcp`，否则 `--transport both`
    （与一次性路径 `server_transport_for()` 的选择一致）。
- 每组在接收端执行一次：
  `server --start --control-socket <workdir>/control-<receiver>-<transport>.sock
  --transport <tcp|quic|both> --port-range 41200-41200 --quic-connections 1
  --quic-udp-buffer 67108864B --checkpoint-bytes 16777216B
  --checkpoint-interval 100ms --idle-timeout 60000ms`；
  组内所有 warm-up 和正式测量用 `send --server-socket <sock>` 依次复用该
  常驻 server；组结束执行 `server --stop --control-socket <sock>` 并确认
  socket 文件已删除。
- 完整矩阵分为 5 个组：
  - 老内核接收端 / tcp：LAN 正向 tcp、auto + WAN 正向 6 条件 tcp、auto，
    共 14 warm-up + 42 正式测量 = 56 个串行会话；
  - 老内核接收端 / quic：LAN 正向 quic + WAN 正向 6 条件 quic，
    7 warm-up + 21 正式测量 = 28 个会话；
  - 新内核接收端 / tcp：LAN 反向 tcp，1 + 3 = 4 个会话；
  - 新内核接收端 / quic：LAN 反向 quic，1 + 3 = 4 个会话；
  - 新内核接收端 / both：LAN 反向 auto，1 + 3 = 4 个会话。
- 每组 warm-up 全部丢弃；正式测量每 cell 3 次，记录吞吐、wall time、
  rc、文件大小、SHA-256、CPU/RSS、线程数、UDP/接口/NIC/IRQ 计数和实际
  transport。
- `send` 侧只传会话级参数（`--parallel`、`--protocol`、`--overwrite`、
  `--server-socket` 等），不传 `--port-range`、`--quic-connections` 等
  server 侧固定参数；这些在 `server --start` 时固定。
- 每次开始/结束均清理 netem；测试前清理 `/dev/shm`，全部完成后清理测试
  目录并确认无残留 qsync 进程。

### 2.2 一次性参照

- LAN 和 WAN 结果来自上一轮 v0.3.0 发布二进制的一次性
  `server --stdio` 矩阵，配置和采集口径见
  [m9-hb-10ge.md](m9-hb-10ge.md)。
- 本轮采用“常驻端完整矩阵 vs 历史一次性结果”的对照方案；两个二进制
  版本不同（HEAD 常驻端 vs v0.3.0 一次性），差异中包含二进制版本差异，
  但本轮没有发现系统性吞吐偏移，且 100 ms/0.1% 等基准点与 W1-0 也一致。
  严格同二进制配对 A/B 仍可后续补做。

## 3. 正确性与运行结果

- 常驻烟测（1 GiB）：9/9 `rc=0`、size/SHA 通过；覆盖 LAN 正向/反向、
  WAN 正向，tcp/quic/auto，以及 `both` 常驻模式。
- 常驻完整矩阵（10 GiB）：72/72 正式测量 `rc=0`、`size_ok=true`、
  `sha_ok=true`；全部组均正常 `--start`/`--stop`，socket 权限均为 `600`。
- 所有 72 个正式 run 的发送/接收 UDP 错误、接收 `UdpRcvbufErrors` 和
  接口 `rx_drop` 均为 0。
- 收集到的 `auto` 选择：
  - LAN 正向：`Tcp`，`auto_bbr=true`（新内核端，直接选 TCP）；
  - LAN 反向：`Tcp`，`auto_bbr=false`，探测 RTT 中位数约 2.34 ms；
  - WAN 正向 6 条件：全部 `Tcp`，`auto_bbr=true`。

## 4. 吞吐对照

### 4.1 LAN 10GE（中位数 MiB/s，变化为常驻相对一次性）

| 方向 | 协议 | 一次性 | 常驻 server | 变化 |
|---|---|---:|---:|---:|
| 正向 | tcp | 1121.1 | 1120.7 | -0.04% |
| 正向 | quic | 216.5 | 218.1 | +0.74% |
| 正向 | auto | 1121.3 | 1120.9 | -0.04% |
| 反向 | tcp | 1115.1 | 1115.4 | +0.03% |
| 反向 | quic | 229.0 | 221.9 | -3.10% |
| 反向 | auto | 1114.9 | 1114.7 | -0.02% |

### 4.2 WAN 正向 6 条件（中位数 MiB/s，变化为常驻相对一次性）

| 条件 | 协议 | 一次性 | 常驻 server | 变化 |
|---|---|---:|---:|---:|
| 100 ms / 0.01% | tcp | 203.4 | 203.0 | -0.20% |
| 100 ms / 0.01% | quic | 169.0 | 168.4 | -0.36% |
| 100 ms / 0.01% | auto | 203.1 | 202.4 | -0.34% |
| 100 ms / 0.1% | tcp | 188.2 | 188.5 | +0.16% |
| 100 ms / 0.1% | quic | 141.6 | 143.7 | +1.48% |
| 100 ms / 0.1% | auto | 187.0 | 189.3 | +1.23% |
| 100 ms / 1% | tcp | 128.4 | 129.6 | +0.93% |
| 100 ms / 1% | quic | 110.1 | 110.9 | +0.73% |
| 100 ms / 1% | auto | 129.5 | 129.4 | -0.08% |
| 200 ms / 0.01% | tcp | 97.4 | 97.5 | +0.10% |
| 200 ms / 0.01% | quic | 97.7 | 96.3 | -1.43% |
| 200 ms / 0.01% | auto | 97.4 | 97.3 | -0.10% |
| 200 ms / 0.1% | tcp | 86.0 | 86.7 | +0.81% |
| 200 ms / 0.1% | quic | 80.0 | 79.4 | -0.75% |
| 200 ms / 0.1% | auto | 86.2 | 85.9 | -0.35% |
| 200 ms / 1% | tcp | 56.6 | 56.3 | -0.53% |
| 200 ms / 1% | quic | 62.9 | 59.4 | -5.56% |
| 200 ms / 1% | auto | 56.6 | 56.4 | -0.35% |

### 4.3 汇总

| 统计 | TCP | QUIC | auto | 全部 |
|---|---:|---:|---:|---:|
| 中位数变化 | +0.06% | -0.55% | -0.09% | -0.06% |
| 最小变化 | -0.53% | -5.56% | -0.35% | -5.56% |
| 最大变化 | +0.93% | +1.48% | +1.23% | +1.48% |

## 5. 观测与解释

1. **吞吐没有系统性差异**：24 组中 22 组在 ±1.5% 内，只有 LAN 反向
   QUIC（-3.10%）和 WAN 200 ms/1% QUIC（-5.56%）超过 2%；这两组一次性
   测量的最大值均高于常驻值，且一次性重复范围本身更宽，更像运行波动而非
   协议/常驻路径退化。
2. **常驻省掉的只是控制面启动开销**：每次会话仍通过 SSH attach，创建新的
   token、TCP listener 或 QUIC endpoint/证书/runtime；已测 endpoint 创建
   约 0.8 ms（N=1）、`attach`→Ready p50 约 10 ms，相对 10 GiB 传输
   （LAN TCP 约 9 s、QUIC 约 48 s、WAN 55–180 s 级）可忽略。分组内连续
   56/28 个会话的复用验证通过，没有端口占用或 busy 残留。
3. **`auto` 行为一致**：两轮都在支持 BBR 的新内核发送端选 TCP+BBR；
   老内核端 LAN 仅 `both` 常驻 server 开启探测，结果同样选 TCP。
4. **采样差异说明**：常驻模式接收端采样到 2 个 qsync 进程（常驻 server
   和 `--attach` 中继），且 `VmHWM` 是常驻进程生命周期高水位，跨会话
   持续累计；因此本轮 CPU/RSS 绝对值不与一次性逐 run 值作严格等价比，
   吞吐与正确性为主要对照指标。
5. **二进制边界**：常驻端必须使用包含常驻实现的 HEAD `9de8845`，一次性
   参照来自 v0.3.0；两者数据面相同、默认值相同，但严格同二进制配对
   A/B 未在本轮执行。当前差异幅度不支持任何默认参数或代码调整。

## 6. 决策与后续

- **结论**：常驻 server 路径在 10GE LAN 双向和 WAN 正向 6 条件下与
  一次性 server 性能等价，功能、端口复用、清理和 SHA-256 均通过。
- 默认一次性 `qsync server --stdio` 路径和默认参数不变；常驻 server
  继续作为可选复用路径，无需为性能修改实现。
- 后续若需严格排除二进制版本影响，可在同一 HEAD 二进制上做一次性/常驻
  配对 A/B；本轮未执行 WAN 反向/老内核 CUBIC 与 50GE/200GE 阶段。
- 相关入口：`experiments/configs/m9-hb-10ge-persistent.json`、
  `experiments/scripts/run_m9_hb.py`、一次性报告
  [m9-hb-10ge.md](m9-hb-10ge.md)、计划
  [m9-high-bandwidth-plan.md](m9-high-bandwidth-plan.md)。

## 7. Raw-data integrity

- 常驻烟测：`results.csv`、`results.jsonl`、`env.json`、逐 run 日志和
  metrics 存在；9/9 `rc=0`、size/SHA 通过。
- 常驻完整矩阵：`results.csv`、`results.jsonl`、`env.json`、逐 run 日志和
  metrics 存在；72/72 正式 run `rc=0`、`size_ok=true`、`sha_ok=true`；
  5 个分组均记录 `PERSISTENT server started/stopped` 且 socket 删除。
- 测试结束后清理两端 `/dev/shm/m9-hb`，确认 netem 已清空且无残留
  qsync 进程；原始结果已拉取到本地 `experiments/results/`（不入库）。
