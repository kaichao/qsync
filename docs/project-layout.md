# qsync 项目目录规划

> 目标：支持 M1～M6 多阶段原型迭代和实验驱动的性能优化，同时避免过度设计。  
> 生产代码只有两个 crate：`qsync-core`（库）和 `qsync`（二进制）。原型与实验不进入发布构建。

## 1. 目录树

```text
qsync/
├── Cargo.toml                     # workspace
├── Cargo.lock
├── Dockerfile                     # builder -> runtime / proto-runtime / m1-runtime / m3-runtime / m5-runtime
├── .dockerignore
├── README.md
├── AGENTS.md
├── CLAUDE.md
├── LICENSE-MIT
├── rust-toolchain.toml
├── .gitignore
├── .github/workflows/ci.yml
│
├── docs/
│   ├── README.md
│   ├── user-guide.md               # 用户操作与运维
│   ├── roadmap.md                  # 计划、缺口和决策记录
│   ├── qsync-design-insights.md
│   ├── v0.1-implementation-spec.md
│   └── project-layout.md
│
├── crates/
│   ├── qsync-core/                # 纯数据平面库，不依赖 clap/ssh
│   │   ├── src/
│   │   │   ├── lib.rs
│   │   │   ├── error.rs
│   │   │   ├── config.rs
│   │   │   ├── chunk.rs
│   │   │   ├── scheduler.rs
│   │   │   ├── buffer.rs
│   │   │   ├── fileio.rs
│   │   │   ├── resource.rs
│   │   │   ├── checksum.rs
│   │   │   ├── protocol/{mod,frame,control}.rs
│   │   │   ├── checkpoint/{mod,bitmap,meta}.rs
│   │   │   └── transfer/{mod,receiver,sender}.rs
│   │   ├── benches/
│   │   └── tests/                 # 含 transfer_loopback.rs
│   └── qsync/                     # 生产二进制 qsync
│       ├── src/
│       │   ├── main.rs
│       │   ├── cli.rs
│       │   ├── client.rs
│       │   ├── client/{options,progress,stdio,transport}.rs
│       │   ├── server.rs
│       │   ├── persistent.rs
│       │   ├── receive.rs
│       │   ├── session.rs
│       │   ├── ssh.rs
│       │   ├── ssh_carriers.rs
│       │   ├── quic.rs
│       │   ├── socks.rs
│       │   ├── flow_balance.rs
│       │   ├── net.rs
│       │   └── tcp.rs
│       └── tests/                 # e2e/{main,common,...}.rs 真实二进制 loopback e2e
│
├── prototypes/
│   ├── Cargo.toml
│   ├── README.md
│   └── src/bin/
│       ├── m1_tcp.rs              # 独立原型，不依赖 core
│       ├── m2_chunk.rs            # 使用 core
│       └── m3_resume.rs           # 使用 core
│
├── experiments/
│   ├── README.md
│   ├── configs/
│   ├── scripts/
│   ├── results/                   # gitignored
│   └── reports/
│
├── scripts/
│   ├── check.sh
│   └── gen-testdata.sh
└── testdata/                      # 大文件不入库
```

## 2. 依赖方向

```text
crates/qsync        -> crates/qsync-core
prototypes          -> crates/qsync-core（M2/M3；M1 不依赖）
experiments/scripts -> 编译后的 qsync / m1-tcp 二进制
```

禁止反向依赖：core 不知道 CLI/SSH，生产代码不知道 prototypes/experiments。

## 3. 阶段映射

| 阶段 | 代码位置 | 实验/验收 |
|---|---|---|
| M1 TCP 原型 | `prototypes/src/bin/m1_tcp.rs` | 连接数/缓冲区扫描，吞吐报告 |
| M2 Chunk 传输 | `qsync-core` + `m2_chunk.rs` | 帧协议、调度、BLAKE3 正确性 |
| M3 断点续传 | `qsync-core` + `m3_resume.rs` | kill -9 恢复、重复传输量 |
| M4 SSH 集成 | `crates/qsync-core/src/transfer` + `crates/qsync` | 一条命令端到端；loopback 集成测试 |
| M5 性能优化 | `crates/qsync` + `experiments/` | 真实 SSH/网卡、参数扫描、瓶颈定位 |
| M6 发布 | docs、CI、release checklist | 容器优先、可安装、可复现 |

原型代码允许粗糙；验证过的逻辑再抽进 `qsync-core`。M4/M5 不再另写原型，直接使用
真实二进制。数据面在 `transfer/`；不保留空 `transport/` 模块。

## 4. 实验规范

- `experiments/configs/`：参数配置，提交到 git。
- `experiments/scripts/`：运行与采集脚本。
- `experiments/results/<experiment>-<timestamp>/`：`meta.json`、`raw.jsonl`、`runs.csv`，不提交。
- `experiments/reports/<experiment>.md`：结论、对比、决策，提交到 git。
- 单变量原则；至少重复 3 次；报告 median/min/max。
- 每次实验先跑丢弃的 warm-up；协议/校验开销用 tmpfs 隔离，端到端吞吐再用磁盘。
- 每次实验记录：commit、rustc/cargo、host/kernel/CPU/NIC/disk、文件大小、命令、配置。
- 先跑 `iperf3`/`fio` 基线，再跑 qsync；报告里明确瓶颈假设。

## 5. Docker 构建

qsync 的主要运行形式是容器内进程。这里的镜像是 **qsync 自身镜像**；receiver
的 sshd 由节点 sshd 或计算框架的 node-agent 提供，qsync 仓库不构建 node-agent
镜像。

- `Dockerfile` 的 `builder` 阶段使用 `rust:1.100.1`，编译 `qsync`、`m1-tcp`、`m2-chunk` 和 `m3-resume`。
- `runtime` 阶段只复制 `qsync`，并安装 `openssh-client`、`ca-certificates`；
  这是发送端/生产运行镜像。
- receiver 需要宿主 sshd 或 node-agent 内置 sshd，并且能执行
  `qsync server --stdio`；数据端口段必须从 sender 可达。
- `proto-runtime` 阶段复制 `m1-tcp`、`m2-chunk` 与 `m3-resume`，用于对比实验；不含 Rust 工具链。
- `m1-runtime` 阶段只复制 `m1-tcp`，保留为 M1 基线镜像。
- `m3-runtime` 阶段只复制 `m3-resume`，用于断点续传实验。
- `m5-runtime` 阶段加入 `openssh-server/client`、`iperf3`、`sysstat`、`iptables`
  等测量/网络工具，用于 M5 的 Docker 真实 sshd 基线、NAT/防火墙验证和续传
  实验；不进入生产镜像，也不是正式 receiver 镜像。
- 构建参数 `HTTP_PROXY`/`HTTPS_PROXY` 只用于 builder 的 cargo 下载，不进入运行镜像。
- `runtime` 是 Dockerfile 的最后阶段，直接 `docker build .` 得到生产镜像；
  实验镜像必须显式指定 `--target`。
- `scripts/build-release.sh` 构建静态 musl tarball 和 `SHA256SUMS`；发布流程
  由 `.github/workflows/release.yml` 在 `v*` tag 上触发。

```bash
docker build --target runtime -t qsync:dev .
docker build --target proto-runtime -t qsync-proto:dev .
docker build --target m1-runtime -t qsync-m1:dev .
docker build --target m3-runtime -t qsync-m3:dev .
docker build --target m5-runtime -t qsync-m5:dev .
```

## 6. 避免过度设计

- 生产只两个 crate；不拆 `transport`/`io`/`server` 独立 crate。
- 不建 `TransportFactory`/`ProtocolRegistry` 插件框架；v0.1 数据面直接实现在
  `transfer/` 中。
- 不建 `xtask`；实验编排先用 shell/Python，复杂了再评估。
- 一个 `prototypes` package 多个 bin，不为每个阶段建 crate。
- 大文件不入库；`testdata/` 只放生成说明。
- 只在出现第二种实现或明确复用需求时再拆模块/抽象。
- qsync 不实现 node-agent；node-agent 属于计算框架。qsync 只依赖 SSH 端点
  执行 `qsync server --stdio`。
- 不做并发多传输常驻服务、守护进程管理器或无 SSH 独立 `qsync receive`；
  常驻 server 仅作为可选串行控制 socket 模式（见
  [persistent-server.md](persistent-server.md)），除非出现“完全不允许 SSH”
  的明确需求，再单独立项无 SSH 接收。SSH pull 型 `qsync receive` 已实现
  （2026-12-30，见 [ssh-data-channel.md](ssh-data-channel.md) §9），复用现有
  控制协议和独立 TCP 数据面，不引入新 crate 或插件层。
