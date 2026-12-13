# M9 D1：多连接 QUIC 原型报告

日期：2026-12-13
状态：D1 原型完成；只验证传输层扩展性，未进入产品代码。

## 1. 目的

验证 `docs/quic-data-plane.md` §13 的多连接设计假设：

- 单条 QUIC 连接约 1–2 Gbps 的用户态瓶颈能否用 N 条独立连接分摊到多核；
- 10GE LAN 显式 QUIC 能否从单连接约 171 MiB/s 提升到数倍；
- 老内核 1 Gbps WAN 能否在保持吞吐的同时降低单核 CPU；
- 10 Gbps WAN、100 ms/0.1% 丢包下多连接能到多少。

D1 不验证 checkpoint、ACK、续传和产品控制协议；这些属于 D2。

## 2. 原型

`prototypes/src/bin/m9_multi.rs`（`m9` feature，未进入默认/发布构建）：

- N 条独立 QUIC 连接；每条连接一个 OS 线程、一个 current-thread Tokio
  runtime、一个 UDP socket/endpoint 和一套 quinn BBRv1。
- server 从 base port 连续绑定 N 个 UDP 端口；client 逐端口建连。
- 总 stream 数固定为 `--streams`，按连接均分；帧按全局 stream 索引条带
  分配，接收端按帧头 offset `pwrite`。
- 只复用 qsync 的 56 B 帧和 BLAKE3 帧校验，没有 chunk/checkpoint/ACK。
- 每条连接独立发送 `OK`，client 每连接确认；所有 SHA-256 由实验脚本在
  两端单独计算。

用 `qsync-builder-musl:dev` 构建 `x86_64-unknown-linux-musl` 静态
二进制，部署到 r01/r02 的 `/root/m9/m9-multi`。

命令示例：

```bash
m9-multi server --listen 0.0.0.0:4433 --expect-bytes 1073741824 \
  --output /dev/shm/m9/dest.bin --connections 8 --streams 8 \
  --cc bbr --udp-buffer-mib 32
m9-multi client --connect 10.255.11.2:4433 --source /dev/shm/m8/source-1024mib.bin \
  --connections 8 --streams 8 --cc bbr --udp-buffer-mib 32
```

实验入口：`experiments/scripts/run_m9_multi.py`；配置：
`experiments/configs/m9-multi.json`。原始结果在
`experiments/results/m9-multi/`，不入库。

## 3. 环境

| 项 | 值 |
|---|---|
| 发送/接收 | r01 与 r02，同一 10GE `eno5`，24 vCPU |
| 内核 | r01 5.4.17（UEK）；r02 3.10.0（CentOS 7） |
| QUIC | quinn 0.11.12，BBRv1，rustls/ring，静态 musl |
| 流数 | 默认 8；N=16 时 16 |
| UDP buffer | 默认每连接 32 MiB；A/B 64 MiB |
| LAN | 无 netem |
| WAN | sender egress netem 100 ms + 0.1% loss，1gbit 或 10gbit |
| 校验 | 每次记录两端 SHA-256；所有有效行均为 true |

WAN 的 netem 只匹配 QUIC base port 起的 N 个 UDP 端口；LAN 用例先清理
qdisc。每个用例记录 client/server 进程 CPU ticks、每连接线程 CPU、RSS、
quinn 的 RTT/cwnd/lost/sent 和每连接吞吐。

## 4. 结果

### 4.1 10GE LAN

| N | 大小 | MiB/s | 相对 N=1 | client cores | server cores | 单连接 CPU 峰值 |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1 GiB | 171.2 | 1.00× | 0.83 | 0.96 | 83.6% / 96.3% |
| 2 | 1 GiB | 275.6 | 1.61× | 1.38 | 1.71 | 73.9% / 94.2% |
| 4 | 1 GiB | 443.3 | 2.59× | 2.18 | 3.43 | 54.9% / 88.0% |
| 8 | 1 GiB | 635.4 | 3.71× | 3.31 | 6.48 | 42.3% / 85.5% |
| 4 | 10 GiB | 488.0 | 2.85× | 2.30 | 3.65 | 59.3% / 91.9% |
| 8 | 10 GiB | 663.8 | 3.88× | 3.34 | 6.96 | 43.3% / 87.7% |
| 16 | 10 GiB | 618.6 | 3.61× | 3.62 | 14.46 | 23.4% / 91.1% |

- 10GE LAN 随 N 近似线性提升到 N=8；N=8 相对 N=1 为 3.7–3.9×。
- N=8 时 server 已用约 6.5–7.0 核，单连接 CPU 85–88%；N=16 时 server
  14.5 核、单连接 91%，总吞吐反而低于 N=8，说明服务端用户态包处理先饱和。
- 1 GiB 与 10 GiB 的 N=8 结果在 635–664 MiB/s，短传输没有明显虚高。
- 64 MiB UDP buffer 的 N=8 10 GiB 为 627.9–644.0 MiB/s（三次中位数
  643.6），不优于 32 MiB 的 663.8；本原型没有 T1 的 sysctl/产品适配差异。

### 4.2 老内核 1 Gbps WAN（r02 sender，100 ms/0.1%）

| N | 大小 | MiB/s | client cores | server cores | 单连接 CPU 峰值 |
|---:|---:|---:|---:|---:|---:|
| 1 | 1 GiB | 98.4 | 0.85 | 0.82 | 84.9% / 82.1% |
| 2 | 1 GiB | 103.5 | 1.19 | 1.17 | 61.6% / 58.9% |
| 4 | 1 GiB | 104.4 | 1.43 | 1.29 | 37.4% / 33.1% |
| 1 | 10 GiB | 108.1 | 0.86 | 0.87 | 85.9% / 87.1% |
| 4 | 10 GiB | 112.4 | 1.48 | 1.35 | 38.5% / 34.3% |

- 1 Gbps 链路已接近上限（112 MiB/s ≈ 0.94 Gbps），N 增大不再提升吞吐。
- 单连接 CPU 从 85–87% 降到 N=2 的约 60%、N=4 的约 34–38%；这正是
  Q-G6 需要的 CPU 余量。
- 代价是总 CPU 从 0.85 核升到 1.4–1.5 核，符合“把单核热点摊到多核”。

### 4.3 10 Gbps WAN（100 ms/0.1%）

| N | 大小 | MiB/s | client cores | server cores | 单连接 CPU 峰值 |
|---:|---:|---:|---:|---:|---:|
| 1 | 1 GiB | 96.3 | 0.42 | 0.64 | 42.4% / 63.5% |
| 4 | 1 GiB | 210.4 | 1.00 | 1.74 | 25.3% / 44.7% |
| 8 | 1 GiB | 265.3 | 1.27 | 2.42 | 16.4% / 31.5% |
| 4 | 10 GiB | 265.6（三次中位数，265.3–269.7） | 1.24 | 2.26 | 31.1% / 58.0% |
| 8 | 10 GiB | 338.5（三次中位数，324.0–343.6） | 1.56 | 3.18 | 21.7% / 41.0% |
| 16 | 10 GiB | 447.7（三次中位数，426.0–455.8） | 2.4 | 9.6–10.1 | 15.9% / 61.7% |
| 32 | 10 GiB | 447.2 | 2.83 | 22.15 | 10.0% / 71.3% |

- 10 Gbps/100 ms/0.1% 下，单连接只有约 96 MiB/s；BBRv1 每流在丢包下
  只能维持约 27–30 MiB/s（N=16 时单连接 28–30 MiB/s）。
- N=8 的 10 GiB 三次为 324.0–343.6 MiB/s（中位数 338.5），低于 D-G3
  的 400 MiB/s；N=16 三次为 426.0–455.8 MiB/s（中位数 447.7，约
  3.6 Gbps），刚过 400，但远低于 4–6 Gbps 目标。
- N=16 时 server 已用 9.6–10.1 核，单连接 CPU 约 62%；不是 CPU 打满，
  而是 BBRv1 每流的丢包响应和 100 ms BDP 限制。
- N=32 没有继续提升：447.2 MiB/s，server 22.15 核，单连接只有约
  14–15 MiB/s；服务端用户态包处理已经饱和，增加连接只是在摊薄每连接
  吞吐，不能解决 10G WAN。
- 64 MiB buffer 的 N=16 三次为 429.9–452.1 MiB/s（中位数 434.8），
  与 32 MiB 的中位数 447.7 在噪声范围内；缓冲不是该场景的主瓶颈。

### 4.4 BBRv2 对照

用现有 M8 quiche 0.30.1 原型（`bbr` 映射到 BBRv2/gcongestion）在同样
10 Gbps netem、100 ms/0.1% 下跑单连接：

| 实现 | 大小 | MiB/s | runs |
|---|---:|---:|---:|
| quinn BBRv1（D1 N=1） | 1 GiB | 96.3 | 1 |
| quiche BBRv2/gcongestion（M8） | 1 GiB | 71.0（70.7–71.2） | 2 |
| quiche BBRv2/gcongestion（M8） | 10 GiB | 65.4（65.3–65.5） | 2 |

- 这不是受控 CC A/B：quiche 原型是单线程异步实现、不同 stream 映射和
  不同缓冲；quinn 原型是每连接一线程。quiche 的客户端 CPU 仅约 38%，
  不能排除实现效率差异。quinn 的 10 GiB 单连接因接收端 `/dev/shm`
  内存不足未完成，同尺寸对照使用 1 GiB。
- 但现有数据没有显示 BBRv2 单独解决 10G WAN：quiche BBRv2 单连接低于
  quinn BBRv1，N=32 也没有超过 N=16。把问题归因于“BBRv1 换 BBRv2”
  缺乏证据；更可能是服务端用户态包处理和栈效率。

### 4.5 正确性

所有成功行均为 `sha_ok=True`，包括 1/10 GiB、N=1/2/4/8/16、LAN/WAN。
帧 checksum、字节计数和最终 SHA-256 一致；未观察到截断、重复写入或
连接间串流。D1 原型没有 checkpoint/续传，kill -9 和 TCP↔QUIC 交叉续传
不在本阶段验证范围。

## 5. 分析

1. **多连接是有效的扩展手段。** 10GE LAN N=8 达到单连接的 3.7–3.9×；
   老内核 1 Gbps WAN 的单核 CPU 从 85–87% 降到 34–38%，吞吐保持
   link rate。
2. **但扩展不是无限的。** 10GE LAN N=16 时 server 14.5 核，吞吐反而
   低于 N=8；每连接的用户态包处理、每线程 runtime 和缓冲成本开始主导。
   最优 N 取决于场景：LAN 约 8，老内核 1 Gbps 约 2–4。
3. **10 Gbps WAN 不能只靠多连接 + BBRv1 解决。** N=8 不达 400 MiB/s，
   N=16 约 448 MiB/s；N=32 仍是 447 MiB/s，server 22.1 核，说明服务端
   用户态包处理已饱和。每流 BBRv1 在 0.1% 丢包/100 ms 下只有约
   28–30 MiB/s。现有 quiche BBRv2 单连接 65.4 MiB/s，也低于 quinn 的
   96.3（实现不同，非受控 CC A/B）。要到 4–6 Gbps 需要 GSO/GRO、
   加密/校验卸载、更高效的用户态栈或批量 ACK，不是单纯改 N/CC。
4. **UDP buffer 不是当前主瓶颈。** 32 vs 64 MiB 在 LAN 和 10G WAN 都
   没有稳定收益；与 T1 的产品结果一致，缓冲只解决溢出，不解决 CC。
5. **原型的绝对值低于产品预期是正常的。** 原型没有产品 T2 的零拷贝
   chunk 写路径、chunk/checkpoint 和 4+ stream 产品调度；D1 只用于
   比较 N 的扩展曲线，不能用 171/664 MiB/s 直接替代产品 LAN 227 MiB/s
   或 WAN 103 MiB/s。

## 6. D1 门槛判定

| 门槛 | 结果 | 判定 |
|---|---|---|
| D-G1 10GE LAN，原型 N=4 ≥2×；产品 500–1100 | N=4 443.3 vs 171.2（2.59×）；N=8 635–664（3.7–3.9×） | 原型门槛通过；443 低于产品 500 目标，待 D2 复测 |
| D-G2 老内核 1 Gbps，N=2–4 吞吐 ≥95%，单核 CPU <70% | N=2 103.5、N=4 104.4 vs 98.4；CPU 峰值 33–62% | 通过 |
| D-G3 10G WAN，N=8 ≥400 | N=8 中位数 338.5；N=16 447.7；N=32 447.2 | N=8 不通过；N=16/32 过 400，但 4–6 Gbps 目标未达，N=32 无增益 |
| D-G4 N=1/默认路径无回归 | 原型独立，生产代码未改；单元测试通过 | D1 范围内通过 |
| D-G5 loopback SHA、kill -9、交叉续传 | SHA 全过；续传不在原型范围 | SHA 通过；续传移到 D2 |

## 7. 结论与建议

- **D1 完成。** 多连接假设在 10GE LAN 和老内核 1 Gbps WAN 上成立；10 Gbps
  WAN 只部分成立：N=8 不足，N=16/32 约 448 MiB/s，且 N=32 时 server
  22 核已饱和。现有 quiche BBRv2 单连接也没有更快，不能把问题归因于
  “连接数不够”或“BBRv1 一换就好”。
- **D2 范围建议**：先实现 `--quic-connections` 产品路径（默认 1），覆盖
  10GE LAN 显式 QUIC 和老内核 1 Gbps WAN 的 CPU 余量；10 Gbps WAN 暂不作为
  产品承诺，下一步应做 GSO/GRO、加密/校验卸载和更高效的用户态栈，
  BBRv2 只作独立 A/B。
- **默认策略不变**：`auto` 在 BBR 可用的 LAN/新内核仍选 TCP；多连接只作为
  显式 QUIC 和 `auto` 在无 BBR 老内核 WAN 的选项，不做运行时自适应 N。
- **下一步**：补关键单元格重复（10GE N=8、1G WAN N=4、10G WAN N=16），
  做 BBRv2 对照和 32 连接原型；D-G1 的绝对门槛按原型/产品分别定义，
  不用原型数字直接卡产品发布。

## 8. 原始数据

- `experiments/results/m9-multi/results-20261213-142302.csv`：10GE LAN
  N=1/2/4/8（1 GiB）+ N=4/8（10 GiB）
- `results-20261213-143055.csv`：老内核 1 Gbps WAN 1/10 GiB
- `results-20261213-143744.csv`：10 Gbps WAN 1 GiB
- `results-20261213-143904.csv`、`results-20261213-150038.csv`：
  10 Gbps WAN 10 GiB N=4/8（共三次）
- `results-20261213-144302.csv`：10 Gbps WAN 10 GiB N=16
- `results-20261213-144458.csv`：10GE LAN 10 GiB N=16
- `results-20261213-144708.csv`、`results-20261213-145110.csv`：
  64 MiB buffer A/B 和 LAN N=8 重复
- `results-20261213-144837.csv`、`results-20261213-145406.csv`：
  10 Gbps WAN N=16 的 32/64 MiB buffer 重复
- `results-20261213-220755.csv`：10 Gbps WAN N=32
- `experiments/results/m8-quic/results-20261213-221012.csv`、
  `results-20261213-222006.csv`：quiche BBRv2 单连接 10 Gbps WAN 对照
  （10 GiB / 1 GiB）

## 9. 限制

- 多数单元格是单次或两次测量；10GE LAN N=8（64 MiB buffer）、10G WAN
  N=4/8/16 有 2–3 次；LAN 1 GiB 的 N=1/2/4/8 和 1 Gbps WAN 仍是单次。
  另一次 3 重复任务在 LAN N=8 时中断，未写入 CSV，不作为数据使用。
- 原型没有 checkpoint/ACK/续传，不能验证产品级恢复语义和 T2 零拷贝收益。
- 原型的每个 shard 各自生成一次性证书；产品设计是一张证书、同一
  `cert_hash`。数据阶段跳过证书校验，因此不影响吞吐对比，但握手成本
  不能代表产品。
- N=32 只用于验证扩展上限，超出产品设计的 1–16 范围；结果没有增益，
  不建议因此放宽产品连接数上限。
- 10 Gbps WAN 由 10GE 链路上的 netem 模拟，不是真实 10G 广域网；RTT/丢包
  可控，但不代表运营商路径的突发丢包和中间盒行为。
- `lost_packets` 来自 quinn path stats，包含用户态判定，不等同于物理丢包。
- 服务器 CPU 是进程 ticks 除以数据阶段 wall；线程 CPU 是
  `CLOCK_THREAD_CPUTIME_ID`，两者都包含 quinn/rustls/ring 和实验脚本之外的
  进程开销。
