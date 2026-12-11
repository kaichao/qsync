# qsync 文档索引

qsync 是一个单文件、高吞吐、可断点续传的点对点传输工具。当前仓库包含
M1/M2/M3 原型、M4 真实二进制链路和实验报告；M5 性能优化尚未开始。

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

## 阶段状态

| 阶段 | 内容 | 状态 |
|---|---|---|
| M1 | 多 TCP 连接吞吐基线 | 完成 |
| M2 | 56 B 帧、BLAKE3、chunk 哈希、ACK | 完成 |
| M3 | `.part`/`.meta`、checkpoint、kill -9 恢复 | 完成 |
| M4 | SSH 控制协议、真实 `qsync` 二进制接入 | 完成（loopback；真实 SSH 待 M5） |
| M5 | 10 GiB/真实网卡性能优化 | 未开始 |
| M6 | 发布与可复现交付 | 未开始 |

## 实验报告

- [M1 TCP baseline](../experiments/reports/m1-tcp-baseline.md)
- [M2 frame/checksum baseline and tuning](../experiments/reports/m2-chunk-baseline.md)
- [M3 kill -9 resume](../experiments/reports/m3-resume.md)
- [M4 SSH control plane and real binary](../experiments/reports/m4-ssh-integration.md)

实验配置和运行脚本在 [`experiments/`](../experiments/README.md)。原始结果在
`experiments/results/`，不入库。测试数据在 `testdata/`，不入库；生成方式见
[`testdata/README.md`](../testdata/README.md)。

## 当前边界

- v0.1 数据面是可信局域网内的明文 TCP，不做 TLS/QUIC/加密。
- 只传输单个普通文件，不做目录、多文件、压缩或增量差异。
- M1/M2 报告使用全零测试数据，适合吞吐测量；M3 使用随机数据，避免全零 chunk
  哈希掩盖 chunk 位置错误。
- M4 真实二进制已经用 JSON Lines 控制协议和 `config` bitmap 取代原型 `READY`
  行；loopback 已验证，真实 SSH、NAT 和 10 GiB 仍待 M5。
- M4 数据面目前在每连接一个阻塞线程上运行，尚未按 spec 的 Tokio 任务模型实现；
  详见 M4 报告。
