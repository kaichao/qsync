# qsync 文档索引

qsync 是一个单文件、高吞吐、可断点续传的点对点传输工具。当前仓库包含
M1/M2/M3 原型、M4 真实二进制链路、M5 容器网络/物理 10GE 基线和实验报告；
M5 的 NAT/防火墙和部分故障注入仍待补。

## 阅读顺序

1. [设计启示](qsync-design-insights.md)：从原始设计讨论中提炼的目标、取舍和
   性能假设。
2. [v0.1 实现规格](v0.1-implementation-spec.md)：当前冻结的协议、CLI、错误码、
   meta/checkpoint 和验收标准。
3. [项目目录规划](project-layout.md)：多阶段原型、实验目录和避免过度设计的
   边界。
4. 根目录 [README](../README.md)：Docker 构建、真实 `qsync send` 和原型命令。
5. [AGENTS.md](../AGENTS.md)：编码代理的构建、测试、协议和 Git 规则。
6. [M4 报告](../experiments/reports/m4-ssh-integration.md)：SSH 控制协议、loopback
   验证和当前限制。
7. [M5 容器报告](../experiments/reports/m5-baseline.md)：真实 sshd 容器网络基线、
   并行度扫描、kill -9 续传和瓶颈结论。
8. [M5 物理 10GE 报告](../experiments/reports/m5-physical.md)：r01/r02 物理机
   1/10 GiB 传输、磁盘/tmpfs 对比和静态 musl 构建。

## 阶段状态

| 阶段 | 内容 | 状态 |
|---|---|---|
| M1 | 多 TCP 连接吞吐基线 | 完成 |
| M2 | 56 B 帧、BLAKE3、chunk 哈希、ACK | 完成 |
| M3 | `.part`/`.meta`、checkpoint、kill -9 恢复 | 完成 |
| M4 | SSH 控制协议、真实 `qsync` 二进制接入 | 完成（loopback） |
| M5 | 10 GiB/真实网卡性能优化 | 进行中：容器网络和物理 10GE 基线完成；NAT/故障注入待补 |
| M6 | 发布与可复现交付 | 未开始 |

## 实验报告

- [M1 TCP baseline](../experiments/reports/m1-tcp-baseline.md)
- [M2 frame/checksum baseline and tuning](../experiments/reports/m2-chunk-baseline.md)
- [M3 kill -9 resume](../experiments/reports/m3-resume.md)
- [M4 SSH control plane and real binary](../experiments/reports/m4-ssh-integration.md)
- [M5 real-SSH container baseline](../experiments/reports/m5-baseline.md)
- [M5 physical 10GE baseline](../experiments/reports/m5-physical.md)

实验配置和运行脚本在 [`experiments/`](../experiments/README.md)。原始结果在
`experiments/results/`，不入库。测试数据在 `testdata/`，不入库；生成方式见
[`testdata/README.md`](../testdata/README.md)。

## 当前边界

- v0.1 数据面是可信局域网内的明文 TCP，不做 TLS/QUIC/加密。
- 只传输单个普通文件，不做目录、多文件、压缩或增量差异。
- M1/M2 报告使用全零测试数据，适合吞吐测量；M3 使用随机数据，避免全零 chunk
  哈希掩盖 chunk 位置错误。
- M4 真实二进制已经用 JSON Lines 控制协议和 `config` bitmap 取代原型 `READY`
  行；loopback 已验证。
- M5 已在 Docker 真实 sshd 容器网络和 r01/r02 物理 10GE 上完成 1/10 GiB
  基线；kill -9 续传已验证。物理机 tmpfs 目标达到 10GE 线速，`/data` 磁盘
  目标约 750 MiB/s。
- NAT/防火墙场景尚未验证。
- ACK 丢失和 rename 后删 meta 前崩溃的故障注入仍未进入 M5 自动化。
- M4/M5 数据面目前在每连接一个阻塞线程上运行，尚未按 spec 的 Tokio 任务模型
  实现；M5 基线没有显示阻塞线程是瓶颈，详见 M5 报告。
