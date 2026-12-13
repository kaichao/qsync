# qsync 设计启示文档

> **来源**：ChatGPT 分享链接 <https://chatgpt.com/share/6b1a3709-a1ac-83e8-8b85-70ee9a362c74>，对话标题《设计 qsync 技术方案》。
> **抓取时间**：2026-12-10，通过 `https_proxy` 调用分享页后端接口取得完整对话 JSON（约 1.27 MB）。
> **原文结构**：两个用户轮次。第一轮产出「技术设计方案」完整版；第二轮要求「继续工程设计，避免过度设计」，产出「最小可实现架构」收敛版。本文去重合并，以收敛版作为实施口径，同时保留完整版的论证与背景。
> **原始数据**：`tmp/raw_chatgpt/share_api.json`（接口原始 JSON）、`tmp/raw_chatgpt/transcript.md`（逐条转写文本）。
> **v0.1 实施口径**：见 `docs/v0.1-implementation-spec.md`；本文保留设计论证与取舍背景，具体协议字节、状态机、默认参数以实现规格为准。

---

## 1. 场景与目标

### 1.1 典型负载

两个节点之间，一次传输**一个** 10 GB 以上、直到 TB 级的大文件，尽可能同时吃满两端 CPU、内存、磁盘和网络。

### 1.2 硬性需求

- 局域网为主，广域网可用；使用体验接近 rsync-over-ssh。
- 基于免密 SSH 做节点间控制信道的通信。
- 克服 rsync-over-ssh 单进程吞吐不足（原文实测局域网不超过约 250 MB/s）。
- 可借鉴 WDT 等工具的并行传输优点，也可用 QUIC 等 UDP 方案。
- 内存上限根据传输节点硬件实际情况自适应分配。
- 数据平面加密可开关：可信局域网关闭加密以换吞吐，不可信网络开启（原始需求；v0.1 暂只实现明文，TLS/QUIC 后续）。
- 数据通道 server 端按需经 SSH 启动，传输完成后停止。
- 工具名为 qsync，计划开源，用 Rust 实现。
- 不过度设计，不引入与核心场景无关的冗余功能。

### 1.3 优先级

1. **极致吞吐**：在给定硬件下逼近链路实际极限。
2. **可靠断点续传**：中断、进程退出后可恢复，已确认数据不重传。
3. 其余（多文件、目录同步、压缩、增量差异等）全部让路。

---

## 2. 核心设计判断（先看这 12 条）

1. **SSH 只做控制，不做数据通道。** SSH 负责认证、远程启动、参数协商和任务状态；数据走独立连接，避免 SSH 单连接加密与进程模型成为瓶颈。
2. **v0.1 数据面用多 TCP 连接，QUIC 是可插拔的第二后端。** QUIC 不一定比 TCP 快；其优势在多流、丢包隔离和连接管理，但用户态协议栈有 CPU 成本，且标准 QUIC 不能关闭加密。
3. **单进程、多 worker。** 并行传输不等于多进程；一个 qsync 进程内运行多个 I/O worker 和网络 worker，用多连接/多流利用多核，同时保留单进程部署的简单性。
4. **Chunk 是调度单位，不是内存单位。** 默认 chunk 16 MiB，但网络 buffer 用独立的 1 MiB 缓冲池；不要把完整 chunk 一次性压进每个 worker。
5. **动态领取 chunk，但保持顺序分配的局部性。** 用原子递增的 chunk 序号分配即可，不需要复杂优先级队列；初始按 ID 递增以利于写盘局部性，慢 worker 才需要动态调整。
6. **网络接收成功 ≠ 断点续传意义上的完成。** 必须区分 `Received`（写入系统缓存）与 `Committed`（数据 + 元数据均持久化），只有后者才能 ACK。
7. **断点续传只需 bitmap + 一个 metadata 文件。** 不需要数据库、事务日志、分布式状态管理。
8. **所有队列必须有界，buffer 必须可归还。** 内存预算的目标是让吞吐达到上限，而不是尽可能多占内存；靠 TCP 接收窗口形成背压。
9. **磁盘与网络必须流水线化。** 禁止「读一个 chunk → 等发送完 → 再读下一个」的串行模型；多个 chunk 同时处于读取、发送、等待确认状态。
10. **先建立可测量基线，再逐项优化。** 不要同时优化网络、磁盘、内存和调度；先做 M1 原型，用真实硬件定参数。
11. **不要过度抽象。** 第一版不设计 `TransportFactory`、`ProtocolRegistry` 之类的框架；等真有第二种协议再提取接口。
12. **源文件身份必须校验。** 恢复时若源文件已被修改，继续传输会把两个版本的数据拼进一个文件，必须中止。

---

## 3. 总体架构

### 3.1 控制平面与数据平面

```text
┌─────────────┐        SSH（控制平面）          ┌─────────────┐
│ qsync client │ ─────────────────────────────▶ │ qsync server │
│  发送端      │  身份认证 / 启动 / 参数 / 状态   │  接收端      │
│             │ ◀───────────────────────────── │             │
│             │                                │             │
│             │   TCP 多连接（数据平面）          │             │
│             │ ═════════════════════════════▶ │             │
│             │   分块数据 / 批量 ACK / 校验      │             │
└─────────────┘                                └─────────────┘
```

- **控制平面（SSH）**：身份认证、服务端按需启动、参数协商、任务状态、断点恢复、完成确认。
- **数据平面（独立连接）**：分块读取、多连接并行、批量写入、吞吐控制、分块校验。v0.1 明文；加密作为后续可插拔层。
- 不需要中心管理节点、常驻守护进程或分布式调度系统。

### 3.2 端到端流程

1. client 通过 SSH 执行远程 qsync 命令（推荐 `ssh user@host qsync server --stdio`）。
2. server 初始化：创建会话、准备 `.part` 目标文件、绑定数据端口。
3. server 通过 SSH 返回数据端口与会话 token；client 随后发送目标路径/文件信息，server 返回 transfer_id 与恢复状态。
4. client 建立多个 TCP 连接（v0.1 只做多 TCP；QUIC 多流后续）。
5. 多 worker 并行读取、发送、接收、按 offset 写入。
6. 接收端批量持久化并 `ACK_COMMIT`；全部 chunk 完成后做最终校验与原子提交。
7. server 清理资源并退出。
8. SSH 控制连接建议保持到任务结束，便于收发状态、恢复与清理；server 另设空闲超时（如 60 秒）防止遗留进程。

### 3.3 内部分层

```text
CLI / Session Manager     参数、SSH、会话生命周期
        │
Transfer Scheduler        chunk 调度、并行度、资源管理、进度
        │
Transport (TCP first)     多连接收发、帧编解码
        │
File I/O Engine           offset 读写的读/写引擎、预分配、缓冲池
        │
Storage + Checkpoint      .part 文件、bitmap、元数据、完整性校验
```

原则：调度与文件处理逻辑不依赖具体网络协议；但第一版不为「未来协议」提前搭框架。

---

## 4. 关键技术决策

| 设计领域 | v0.1 决策 | 说明 |
|---|---|---|
| 语言 | Rust stable | 性能接近 C/C++，内存安全，生态适合网络与并行 I/O |
| 异步运行时 | Tokio | 网络连接、任务调度、控制消息；文件 I/O 可走专用阻塞线程 |
| 控制信道 | 系统 OpenSSH | 复用用户公钥认证，不自实现 SSH、不保存私钥 |
| 数据协议 | 多连接 TCP | v0.1 唯一数据协议；明文，仅限可信局域网 |
| 可选协议 | QUIC（Quinn，后续） | 第二阶段评估；WAN 价值需实测证明 |
| 加密 | v0.1 不加密；TCP+TLS/QUIC 后续 | 明文模式仅用于可信局域网，不防窃听/MITM |
| 并行模型 | 单进程多 worker，一个 worker 对一个 TCP 连接 | 动态领取 chunk |
| 分块 | 默认 16 MiB，可配置 4～64 MiB | 调度与恢复粒度 |
| 缓冲 | 固定大小 buffer pool + 有界队列 | 1 MiB buffer；默认 8 worker × 2 个/worker |
| 内存 | 两端独立计算预算 | `min(用户上限, MemAvailable×20%, 1 GiB)` |
| 文件 I/O | offset-based 并行读写 | `read_at` / `write_at`，禁止共享文件指针 `seek+write` |
| 校验 | 帧级 BLAKE3 + chunk 哈希 | 每 1 MiB 帧校验；每 chunk 32 B 哈希入 meta |
| 断点续传 | bitmap + chunk 哈希 + 单个 meta 文件 | 批量 checkpoint；meta 用紧凑二进制 |
| 目标文件 | `.part` + 原子 rename | 临时文件与目标同文件系统 |
| 部署 | SSH 按需启动 server | 无常驻服务、无 systemd 单元 |
| 平台 | v0.1 仅 Linux | macOS/Windows 后续；不让跨平台抽象拖累第一版 |

### 4.1 为什么 Rust

- 性能接近 C/C++，可直接使用 Linux 系统调用。
- 内存安全，适合多线程、并行 I/O、网络与异步任务。
- Tokio 生态成熟；`rustix`/`nix` 可调底层接口，后期可接 `io_uring`。
- 易于构建依赖较少的可执行文件，方便在服务器之间部署。

不建议第一版大量使用 `unsafe` 或自研网络协议；先用成熟库建立性能基线，再凭 profiling 决定优化点。

### 4.2 为什么 TCP 先行、QUIC 后置

- QUIC 的优势是多流复用、流级丢包隔离、现代拥塞控制与连接管理；但吞吐仍受 CPU、网卡、UDP 缓冲、操作系统与网络设备影响。
- 40/100GbE 下用户态协议栈的 CPU 开销可能成为瓶颈。
- QUIC 标准要求加密，无法像 TCP 一样提供「明文高速」模式。
- 多 TCP 连接成熟、易调优、兼容性好，能有效利用多核与带宽；适合作为第一版性能基准。
- 多条 TCP 连接在共享 WAN 链路上可能形成多个独立拥塞流，占用不成比例带宽，因此连接数必须可配置、默认值要保守。
- **QUIC 不是必须完成的功能**：若 TCP 多连接已逼近目标 LAN 的磁盘/网络上限，没必要为「功能完整」而加入。

---

## 5. 传输引擎设计

### 5.1 Chunk 定义

```rust
pub struct Chunk {
    pub id: u64,
    pub offset: u64,
    pub length: u32,
}
```

位置完全由文件大小、chunk 大小和 id 推导：

```text
offset = id × chunk_size
length = min(chunk_size, file_size - offset)
```

因此元数据无需保存每个 chunk 的 offset/length；保存文件大小、chunk 大小、chunk 总数、完成状态 bitmap、每 chunk 32 B 哈希与源文件身份即可。

### 5.2 调度器

```rust
pub struct Scheduler {
    next_chunk: AtomicU64,
    chunk_count: u64,
    completed: Bitmap,
}
```

流程：

1. 初始化时读取已有 bitmap（断点恢复场景）。
2. 从 chunk 0 开始扫描未完成的 chunk。
3. worker 原子领取一个 chunk。
4. 传输完成后等待接收端 `ACK_COMMIT`。
5. 成功后更新本地已确认状态。
6. 失败/连接断开时重新入队。

第一版不需要动态改变 chunk 大小，也不需要多优先级队列。单机进程内默认 8 个 worker，原子计数器或 `Mutex` 队列足够。

### 5.3 关键原则：chunk 只有一个有效 owner

同一个 chunk 不能同时被两个连接写入。v0.1 连接断开时直接中止整个传输，重跑后按 bitmap 续传，不做进程内重连；后续若实现自动重连，必须先取消旧 owner、确认其停止，再把未确认 chunk 重新入队。

### 5.4 并行度

原文给出的实验起点（不是最佳值）：

| 网络环境 | 初始连接数 |
|---|---:|
| 1GbE | 2～4 |
| 10GbE | 4～8 |
| 25GbE | 4～16 |
| 40/100GbE | 8～32 |
| WAN | 4～16，按 RTT 与丢包调整 |

实际取值需综合：网卡带宽、CPU 核数、单连接吞吐、RTT、丢包率、磁盘读写速度。v0.1 固定默认 8，允许手动覆盖；自动探测与运行时调整留到 M5，避免第一版引入调参复杂度。

```bash
qsync send source.dat user@node:/data/source.dat
qsync send source.dat user@node:/data/source.dat --parallel 16
```

### 5.5 流水线与背压

发送端应形成流水线：

```text
磁盘读取 ──▶ Buffer Pool ──▶ TCP 发送
             （有界队列，多个 chunk 可同时处于读取/发送/等待确认）
```

- 不允许无限预读；队列有界，总内存始终在预算内。
- 接收端写入变慢时，通过 TCP 接收窗口自然背压，网络线程不能无限堆数据。
- 发送端磁盘读取变慢时，也不能让网络线程积压大量无效任务。

### 5.6 内存预算

发送端与接收端**各自独立**评估，不能假设两端内存相同：

```text
M = min(M_limit, M_available × 20%, 1 GiB)
```

- `M_limit`：用户指定上限（`--memory-limit auto|512M|2G`）。
- `M_available`：当前系统可用内存（`MemAvailable`）。
- 1 GiB 是自动模式的绝对上限，避免大内存服务器自动占太多。

内存管理只保留一个 Resource Manager 计算 buffer pool 大小，不发展成独立复杂子系统。

### 5.7 Buffer Pool

- 使用固定数量、可复用的 buffer，不为每个 chunk 申请/释放内存。
- 用有界 channel 管理借用与归还。
- v0.1 默认：buffer 1 MiB × 2/worker；8 个 worker，合计约 16 MiB 数据缓冲。
- 一个 16 MiB chunk 拆成 16 个 1 MiB 网络帧流式发送，经缓冲池分段处理；不按整 chunk 分配内存。

**核心目标：让吞吐达到上限，而不是尽可能多地使用内存。**

### 5.8 文件 I/O

发送端：

- 顺序或近似顺序读取；多 worker 并发读取不同 offset。
- 尽量减少不必要的数据复制。
- 按存储设备特征调整预读与缓冲。

接收端：

- 预先创建 `.part`，尽量用 `fallocate` 预分配。
- 使用 `std::os::unix::fs::FileExt::write_at()` 等 offset 写入。
- **必须处理短读、短写**，不能假定一次调用写完全部数据。
- 禁止共享文件指针 + `seek + write`，避免锁与位置竞争。
- 定期同步检查点，而不是每小块都 `fdatasync`。

I/O 与异步运行时的边界：

- Tokio 负责网络、异步读写、任务生命周期与控制消息。
- 普通磁盘 I/O 先放入专用阻塞线程池，避免阻塞 Tokio 核心运行时。
- 后期再针对 Linux 评估 `io_uring`。

### 5.9 Zero-copy 的定位

分阶段推进，不作为架构前提：

| 阶段 | 方案 | 目标 |
|---|---|---|
| 初期 | Buffered I/O | 简单可靠，建立性能基线 |
| 中期 | 减少内存复制、复用 buffer | 降低 CPU 开销 |
| 后期 | io_uring、splice 等 | 优化 Linux 高吞吐路径 |

`sendfile`/`splice` 适合特定数据路径，但无法直接完成需要用户态加密或应用层校验的处理；QUIC 数据必须经过用户态协议栈，不能简单套用「文件到 TCP socket」的零拷贝。因此 zero-copy 只能是可选底层优化。

### 5.10 写盘局部性

- 动态领取 chunk ≠ 随机写盘。初始调度按 chunk ID 递增分配，尽量保持接收端写入局部性。
- SSD 上适当的并行 offset 写入通常没问题；机械盘随机写会明显掉速，后续应按存储类型调整并行度。

---

## 6. 协议设计

### 6.1 第一版：极简应用层协议

不引入 HTTP、gRPC、RPC 框架或消息总线。TCP 与未来 QUIC 共享同一套应用层消息定义。

**数据帧（固定 56 字节头 + 负载）：**

```text
offset  size  field
0       1     Frame Type
1       3     Reserved (0)
4       8     Chunk ID        u64
12      8     Offset          u64
20      4     Length          u32
24      32    Checksum        BLAKE3-256(payload)
56      N     Payload
```

要求：

- 整数统一网络字节序（大端）；offset/chunk ID 用无符号 64 位。
- 单帧负载上限 1 MiB；不能按未验证长度直接分配大内存。
- TCP 是字节流，必须靠固定头 + length 切帧，自行处理粘包/半包。
- 所有来自网络的 offset、length、chunk_id 都要做范围校验，防止越界写入与重复提交。
- `Checksum` 是**当前帧 payload** 的 BLAKE3-256，不是整个 chunk。接收端按帧校验后，以每帧 32 B 校验值为输入增量计算 chunk 哈希，提交时写入 meta；这样每个 payload 只做一次全量 BLAKE3。
- 发送端按 1 MiB 帧流式读取和发送，不需要为每个 worker 分配完整 16 MiB chunk 缓冲；接收端同样按帧写入并增量哈希。

**v0.1 数据连接承载：**

- `AUTH` / `AUTH_OK`
- `CHUNK_DATA`
- `ACK_COMMIT`（批量确认一组 chunk）
- `ERROR`

`finish` / `result` 走 SSH 控制信道，不在数据连接上发送。不需要独立 TCP 控制连接；会话全局状态用进程内共享结构管理。

### 6.2 会话控制消息（经 SSH stdio）

v0.1 使用 UTF-8 JSON Lines：一行一个对象，server stdout 只放控制消息，日志全部走 stderr。

| 消息 | 方向 | 作用 |
|---|---|---|
| `ready` | S→C | 协议版本、数据端口、会话 token |
| `file_info` | C→S | 目标路径、overwrite、文件大小、chunk 大小、并行度、源文件身份 |
| `config` | S→C | transfer_id、chunk 大小、已完成 bitmap、已完成数量 |
| `error` | S→C | 错误码与消息 |
| `finish` | C→S | 所有 chunk 已确认，请求最终提交 |
| `result` | S→C | 成功/失败、字节数、耗时 |

数据连接只做 AUTH、CHUNK_DATA、ACK_COMMIT、ERROR；`finish`/`result` 走 SSH。完整 JSON 字段与 bitmap 编码见 `docs/v0.1-implementation-spec.md` 第 5 节。

### 6.3 ACK：两级状态

| 状态 | 含义 |
|---|---|
| Received | 接收端已收到并写入系统缓存 |
| Committed | 接收端已完成数据持久化 + checkpoint 提交 |

发送端可以连续发送多个 chunk，不必逐块等待磁盘同步。接收端批量写盘、批量 `fdatasync`、提交 bitmap 与 chunk 哈希后，再返回 `ACK_COMMIT [chunk 列表]`。

v0.1 不需要复杂 ACK 窗口算法：每 worker 限制 2 个已发送未 commit 的 chunk，收到提交确认后补充任务。已 committed 的 chunk 重复到达时，接收端只回 ACK、不重写（幂等）。

### 6.4 QUIC 映射（后续）

- 一个会话一个 QUIC connection，内部建立多条长期双向 stream。
- 每条 stream 绑定 worker，处理多个 chunk；**不要为每个 chunk 建一条 stream**。
- 复用同一套应用层消息；TCP 的 length 切帧逻辑在 QUIC 上可简化，但仍需保留消息语义与上限校验。

---

## 7. 断点续传与可靠性

### 7.1 临时文件与元数据

目标 `/data/archive.dat` 传输期间使用：

```text
/data/archive.dat.qsync.part   # 实际数据
/data/archive.dat.qsync.meta   # 会话与完成状态
```

建议元数据结构：

```rust
struct TransferMeta {
    version: u32,
    transfer_id: [u8; 16],

    file_size: u64,
    chunk_size: u32,
    chunk_count: u64,

    source_size: u64,
    source_mtime_ns: i64,
    source_ino: u64,
    source_dev: u64,

    completed_bitmap: Vec<u8>,
    chunk_hashes: Vec<[u8; 32]>, // 每 chunk 一个，按 chunk_id 顺序
}
```

- meta 用紧凑二进制（固定头 + bitmap + 哈希 + 末尾 BLAKE3 校验），不用 JSON；JSON 只用于 SSH 控制消息。
- `completed_bitmap` 用 bitmap，不是每 chunk 一条记录；`chunk_hashes` 每块 32 B。
- 按 16 MiB 分块，meta 规模：

| 文件 | chunk 数 | bitmap | 哈希 | 合计 |
|---|---:|---:|---:|---:|
| 10 GiB | 640 | 80 B | 20 KiB | 约 20 KiB |
| 100 GiB | 6,400 | 800 B | 200 KiB | 约 201 KiB |
| 1 TiB | 65,536 | 8 KiB | 2 MiB | 约 2.01 MiB |
| 10 TiB | 655,360 | 80 KiB | 20 MiB | 约 20 MiB |

100 GB 文件的 meta 只有约 200 KB，16 MiB chunk 完全够用；不要为了省 meta 把 chunk 加大，加大 chunk 会放大失败重传窗口。10 TiB 以上再考虑 64 MiB chunk 或独立 append-only 哈希文件。

- 不需要 SQLite/PostgreSQL 或任何数据库。

### 7.2 提交顺序（不能简化过头）

```text
写入 chunk 数据（帧校验 + 增量计算 chunk 哈希）
       │
       ▼
fdatasync(.part)
       │
       ▼
更新 bitmap 与 chunk_hashes（内存）
       │
       ▼
写入临时 metadata
       │
       ▼
fsync(metadata)
       │
       ▼
rename(metadata.tmp, metadata)
       │
       ▼
fsync(metadata 所在目录)
       │
       ▼
ACK_COMMIT
```

- 只有数据和 metadata 都达到所需持久性，才能返回 `ACK_COMMIT`。
- metadata 更新用「临时文件 + 原子 rename」，必要时同步目录。
- v0.1 采用批量检查点：每完成 16 MiB 或距上次提交 100 毫秒触发一次（有 pending 才执行）；先到先做。
- 目录同步可以合并到每个 checkpoint 批次执行，不必每块都做。

### 7.3 崩溃语义

| 崩溃时点 | 恢复行为 |
|---|---|
| 数据已写入、bitmap 未提交 | 该 chunk 重新传输 |
| bitmap 已提交、数据未持久化 | 不允许出现这种提交顺序（由 7.2 保证） |
| bitmap 与 chunk 哈希已提交、ACK 丢失 | 发送端重传；接收端按 bitmap 只回 ACK，不重写 |
| metadata 临时文件尚未 rename | 使用旧版本 metadata |
| `.part` 已 rename 为最终文件、metadata 尚未清理 | 识别目标文件已提交，不重新创建/覆盖 |
| 网络中断/进程退出 | 保留 `.part` 与 `.meta`，按 bitmap 恢复 |

### 7.4 恢复流程

1. client 重新连接 server（SSH 启动新 server 实例）。
2. server 加载 `.meta`，校验 magic、version、长度字段与末尾 BLAKE3 校验。
3. 校验 `.part` 大小、chunk 参数、源文件身份信息。
4. 返回已提交 chunk 的 bitmap；chunk 哈希保留在 server 的 meta 中。
5. client 计算剩余 chunk。
6. 重新调度未完成 chunk。
7. 全部完成后执行最终持久化与原子提交（v0.1 不做全文件哈希）。

### 7.5 源文件身份（容易被忽略）

若传输到 50% 时源文件被修改，只检查文件大小会把两个版本的数据拼进目标文件。v0.1 采集：

- 文件大小 `size`
- 修改时间 `mtime_ns`
- inode `ino`
- 设备标识 `dev`

策略：

1. client 打开源文件后 `fstat` 记录上述身份，随 `file_info` 发给 server。
2. 每读完一个 chunk 再 `fstat` 一次；size 或 mtime_ns 变化立即中止（退出码 7）。
3. 恢复时重新 `stat` 路径并比较；不一致直接报错，不猜测内容是否相同。
4. 路径在传输中被替换（新 inode）时，已打开的 fd 仍指向旧 inode，传输内容自洽；但下次续传会因 inode 不同而拒绝。

**v0.1 不默认计算全文件 SHA-256/BLAKE3**：这会在正式传输前额外完整读一遍文件，大文件代价很高；也不提供 `--verify-source`。源文件在传输期间发生变化时，应中止传输。

### 7.6 完整性校验策略

| 策略 | 说明 |
|---|---|
| 帧校验 | 每个 1 MiB payload 传输时计算 BLAKE3-256，默认 |
| chunk 哈希 | 接收端增量计算 32 B，提交时写入 meta；用于记录与后续校验 |
| 全文件校验 | 后续可选；v0.1 不做，避免多一次完整读盘 |

v0.1 默认不重读 `.part` 校验已完成的 chunk；chunk 哈希先作为持久化记录保留，后续可通过显式校验使用。

### 7.7 最终提交

1. 确认所有 chunk 均已提交（bitmap 全 1）。
2. 确认每个 chunk 都有 32 B 哈希记录（v0.1 不做全文件哈希）。
3. 同步 `.part`。
4. 原子 rename `.part` → 正式目标文件。
5. 同步目标目录。
6. 清理 metadata。
7. 向 client 返回成功。

- `.part` 与最终文件必须在同一文件系统，保证 rename 原子性。
- 目标文件已存在时默认拒绝覆盖，需 `--overwrite` 显式授权。

### 7.8 异常处理原则

| 异常 | 处理 |
|---|---|
| SSH 连接失败 | 终止启动流程 |
| server 启动失败 | 返回远程错误信息 |
| 数据端口无法连接 | 报告防火墙/端口问题 |
| TCP 连接中断 | v0.1 中止传输；重跑命令按 bitmap 续传（不自动重连） |
| 磁盘空间不足 | 立即停止接收 |
| 写入失败 | 不确认该 chunk |
| 校验失败 | 中止连接；重跑时该 chunk 重传 |
| 源文件变化 | 中止传输 |
| client 进程退出 | 保留已提交检查点 |
| server 异常退出 | 保留 `.part` 与 `.meta` |
| 最终 rename 失败 | 保留临时文件，报告提交失败 |

v0.1 不做进程内自动重连与无限重试；连接失败即中止，用户重跑续传。后续若加入重试，区分临时网络错误、可恢复 I/O 错误、不可恢复文件错误、协议错误、用户配置错误，并设置次数上限与退避。

---

## 8. SSH 启动与 Server 生命周期

### 8.1 自动模式（默认）

```bash
qsync send large.dat user@node01:/data/large.dat
```

client 内部执行：

```text
ssh user@node01 qsync server --stdio
```

- SSH stdin/stdout：控制消息。
- SSH stderr：server 日志。
- 独立 TCP 端口：文件数据。
- SSH 进程保持到传输完成。

### 8.2 数据端口与会话认证

- 数据端口由 server 动态分配，避免固定端口冲突；支持指定端口范围或固定端口。
- 通过 SSH 返回实际监听端口。
- 使用随机生成的 256-bit 会话令牌；令牌由 SSH `ready` 下发，client 在数据连接 `AUTH` 时回传，绑定本次会话，结束即失效。v0.1 明文传输，仅限可信局域网。
- 关闭数据加密时仍必须保留身份认证，防止其他主机伪装成合法接收端；v0.1 的 AUTH 不防窃听，这是明确的威胁模型边界。
- 未授权连接直接拒绝；限制单次会话的数据连接数。
- 若接收端只放行 SSH 端口，独立数据端口可能连不通：支持 `--port-range`，并在失败时清楚报告防火墙原因。
- 第一版只支持发送端主动连接接收端，不做反向连接、NAT 穿透、P2P 打洞。

### 8.3 无常驻守护进程

每次传输有明确开始与结束：

```text
SSH Start → Server Init → TCP Listen → Data Transfer → Checkpoint → Commit → Server Exit
```

不需要常驻 server，也不需要 systemd 服务。

### 8.4 异常退出

client 或 SSH 意外断开时，server：

1. 停止接受新数据连接。
2. 保存已提交 checkpoint。
3. 等待短暂清理时间（空闲超时示例 60 秒，可配置）。
4. 关闭文件并退出。

---

## 9. 性能设计与验证

### 9.1 吞吐上限模型

```text
T_max = min(T_source, T_network, T_destination, T_CPU)
```

- `T_source`：源存储读取能力。
- `T_network`：网络实际吞吐。
- `T_destination`：目标存储写入能力。
- `T_CPU`：加密、校验、协议处理能支撑的数据速率。

理论带宽参考：

| 网络 | 理论带宽 | 理论数据吞吐 |
|---|---:|---:|
| 1GbE | 1 Gbps | 125 MB/s |
| 10GbE | 10 Gbps | 1.25 GB/s |
| 25GbE | 25 Gbps | 3.125 GB/s |
| 40GbE | 40 Gbps | 5 GB/s |
| 100GbE | 100 Gbps | 12.5 GB/s |

实际还需扣除 Ethernet/IP/TCP/QUIC 开销，并受网卡、PCIe、NUMA、磁盘与 CPU 限制。

### 9.2 优化实施顺序

**不要同时优化网络、磁盘、内存和调度。先建立可测量基线，逐个消除瓶颈。**

| 顺序 | 优化内容 | 重要性 |
|---|---|---:|
| 1 | 多 TCP 连接 | 极高 |
| 2 | 并行 offset I/O | 极高 |
| 3 | 有界 buffer pool | 极高 |
| 4 | 磁盘与网络流水线 | 极高 |
| 5 | 减少内存复制 | 高 |
| 6 | 批量 checkpoint | 高 |
| 7 | socket buffer 调优 | 高 |
| 8 | io_uring | 中 |
| 9 | NUMA 与 CPU 亲和性 | 中 |
| 10 | QUIC | 独立扩展方向 |

v0.1 只覆盖 1～4 与 6；第 5 项只做基本的缓冲区复用，7～10 全部留到后续。

### 9.3 先做 M1 基准原型

在写完整 qsync 之前，先写一个几百行规模的 TCP 多连接原型：

```text
File Read → Buffer Pool → N TCP Connections → Receiver → File Write
```

不接 SSH、不做 checkpoint、不算哈希。测试：

- 1、2、4、8、16、32 个连接。
- 不同 buffer 大小与数量。
- 内存到内存（纯网络极限）。
- 磁盘到磁盘（端到端极限）。

目的：在目标硬件上确定 worker 模型与资源参数，避免完整程序写完才发现瓶颈在某个简单 I/O 路径。

完整版方案还建议：

- **连接数扫描**：找吞吐与 CPU 开销的平衡点。
- **加密开销**：TCP 明文 vs TCP+TLS vs QUIC。
- **内存预算**：改变上限，观察 buffer 不足何时导致掉速。
- **断点续传故障注入**：不同进度杀进程，验证完整性与重复传输量。

### 9.4 性能监控输出

建议实时显示：

```text
Transfer:       42.6 GiB / 100 GiB
Progress:       42.6%
Throughput:     2.85 GiB/s
Average:        2.71 GiB/s
Connections:    16
CPU:            185%
Memory:         256 MiB
ETA:            21s
```

CPU 百分比可超过 100%（多核累计）。日志记录每个 worker 的累计发送字节与错误次数，便于 profiling。

### 9.5 WAN 注意事项

- **BDP = Bandwidth × RTT**。例：10 Gbps、RTT 50 ms → 在途数据量约 62.5 MB（原文写 62.5 GB，按单位换算应为 62.5 MB；结论不变：它表示维持链路满负荷所需的在途数据量，不代表应分配这么多内存）。
- 启用 TCP window scaling，检查收发缓冲区，避免人为设置过小的 socket buffer。
- 不要盲目把 socket buffer 调到最大值；在 WAN 上按不同 RTT 实测。
- 多 TCP 连接在共享链路上可能不公平地占用带宽，连接数应可配置。

### 9.6 CPU 与 NUMA

25GbE 以上关注：网络中断/软中断、收发线程是否集中在单核、NUMA 跨节点内存访问、文件 I/O 与网卡是否不同 NUMA、加密/哈希是否成瓶颈。

第一版使用操作系统默认调度，不引入 CPU 亲和性配置；先靠 `perf`、`pidstat`、`iostat`、`ethtool` 定位，再考虑绑定与 NUMA 优化。

### 9.7 加密模式

| 模式 | 传输协议 | 加密 | 适用环境 | v0.1 |
|---|---|---|---|---|
| TCP | 多 TCP 连接 | 关闭 | 可信局域网 | 唯一模式 |
| TCP+TLS | 多 TCP 连接 | 开启 | 需要加密的 TCP 环境 | 后续 |
| QUIC | QUIC | TLS 1.3（不可关闭） | WAN、复杂网络 | 后续 |

SSH 控制信道始终加密，与数据平面是否加密无关。v0.1 数据面明文，仅限可信局域网；不防窃听与主动 MITM。

---

## 10. 命令行接口

### 10.1 基本用法

```bash
qsync send local-file user@host:/path/file
```

目标必须是文件路径，不能是目录或以 `/` 结尾。示例：

```bash
qsync send observation.dat user@compute01:/data/observation.dat
```

默认行为：SSH 连接 → 启动远程 server → 协商参数 → 使用默认 8 个并行连接 → 明文传输单文件 → 完成校验 → 自动关闭 server。

### 10.2 典型场景

```bash
# 局域网明文高速（v0.1 唯一支持的传输模式）
qsync send observation.dat user@node01:/data/observation.dat --encrypt off

# 指定并行连接数
qsync send observation.dat user@node01:/data/observation.dat --parallel 16

# 指定内存上限
qsync send observation.dat user@node01:/data/observation.dat --memory-limit 512M

# 指定数据端口范围
qsync send observation.dat user@node01:/data/observation.dat --port-range 41000-41100
```

断点续传默认自动启用，不提供 `--resume` 开关。QUIC/TLS 示例属于后续版本，v0.1 不支持。

### 10.3 参数表（v0.1 口径）

| 参数 | 说明 | 默认值 |
|---|---|---|
| `--protocol` | v0.1 仅 `tcp` | tcp |
| `--encrypt` | v0.1 仅 `off` | off |
| `--parallel` | 并行 TCP 连接数，1～32 | 8 |
| `--chunk-size` | 分块大小，4～64 MiB | 16 MiB |
| `--memory-limit` | 内存预算 auto / 512M / 2G | auto |
| `--overwrite` | 允许覆盖目标/重建残留状态 | false |
| `--port-range` | 数据端口范围 | ephemeral |
| `--ssh` | SSH 命令路径 | ssh |
| `--remote-bin` | 远端 qsync 路径 | qsync |
| `--verbose` | 详细日志到 stderr | false |

断点续传默认自动启用，不提供 `--resume` 开关。v0.1 不提供 `--socket-buffer`、`--verify`、`--protocol quic`、`--encrypt on`；传入直接报用法错误。CLI 只暴露真正需要用户调整的参数。

---

## 11. 安全与平台

### 11.1 安全边界

- 继续使用系统 OpenSSH，复用用户现有公钥认证；不保存私钥，不自行实现 SSH。
- 数据会话使用不可预测的随机 ID 与一次性认证令牌；令牌不得写入普通日志。
- server 对目标路径做规范化与权限检查；默认不允许覆盖。
- 限制单会话连接数、数据帧大小与内存分配。
- 校验所有网络输入的 offset、length、chunk_id；防止重复提交与越界写入。
- v0.1 数据面明文，仅限可信局域网；不防窃听、不防主动 MITM，AUTH token 也以明文传输。不可信网络必须等 TCP+TLS 或 QUIC 版本。
- **SSH 命令执行注意参数转义**：不能把用户输入的目标路径直接拼进 Shell 命令；使用受控远程命令入口与明确参数编码。

### 11.2 平台策略

第一版优先 Linux：

- 高速传输目标环境主要是 Linux 服务器。
- `io_uring`、`splice`、`fallocate` 等优化接口成熟。
- HPC/大规模存储环境通常使用 Linux。

后续再扩展 macOS/Windows；不要让跨平台抽象限制第一阶段性能。Linux 高级 I/O 优化放在独立 backend，保留可移植的普通 I/O 实现。

### 11.3 开源与工程规范

- 定位小而专注的系统工具，不做通用文件管理平台。
- 提供 README、编译安装、SSH 配置示例、局域网/WAN 示例、性能测试方法、协议说明、断点续传说明、各传输模式安全说明。
- 许可证采用 MIT；README、Cargo metadata 与 LICENSE-MIT 保持一致。
- 发布前检查 GitHub 仓库名、crates.io 包名与商标冲突（q → Quick Sync）。

---

## 12. 第一版边界与里程碑

### 12.1 v0.1 必须实现

- Rust 单进程。
- Tokio 网络运行时。
- SSH 控制信道，按需启动/退出 server。
- 多 TCP 连接，一个 worker 一个连接。
- 单文件传输，10 GB 以上；不做目录/多文件。
- 固定大小 chunk，动态分配；默认 16 MiB。
- 有界 buffer pool，按公式计算内存预算；默认 8 worker。
- 并行 offset 文件 I/O。
- 帧级 BLAKE3 + 每 chunk 32 B 哈希写入 meta。
- bitmap + chunk 哈希断点续传 + 批量持久化 checkpoint。
- `.part` 临时文件 + 原子 rename。
- 实时吞吐与进度显示。
- 网络中断、进程退出后可恢复（重跑命令续传）。
- 明文 TCP，仅限可信局域网；v0.1 不做数据加密。

### 12.2 明确不做

- 数据加密/TLS（明文限定可信局域网）。
- QUIC（保留扩展位置，不提前搭抽象）。
- 文件压缩。
- 增量差异计算（rsync 式）。
- 目录递归、多文件并发、多节点广播。
- 文件去重、文件版本管理。
- NAT 穿透、P2P 打洞。
- 复杂流量调度/QoS、中心化管理服务、Web 管理界面。
- io_uring、O_DIRECT 专用实现（后续评估）。
- 自动并行度探测、运行时自适应调参、socket buffer 调优。
- 全文件哈希校验（v0.1 只做帧级 + chunk 哈希）。
- 动态复杂调度算法。
- 后台常驻服务。

不压缩的理由：高速局域网 + 大文件场景下，压缩增加 CPU 负担和额外数据路径；WAN 确有需求时再单独评估。

### 12.3 六个里程碑

| 里程碑 | 内容 | 验收 |
|---|---|---|
| M1 | TCP 性能原型：两个独立进程，文件读→多连接→文件写 | 能测出单连接与多连接的性能差异 |
| M2 | Chunk 传输：chunk、调度器、buffer pool、分块校验 | 单文件多连接并行传输，结果完全一致 |
| M3 | 可靠断点续传：metadata、bitmap、批量 checkpoint、恢复逻辑 | 任意进度杀进程，重跑可恢复 |
| M4 | SSH 集成：自动启动远程 server、建立独立 TCP 数据连接、自动清理 | 一条 qsync 命令完成整个传输 |
| M5 | 资源管理与性能优化：自适应内存、并行度选择、I/O profiling | 在目标网络与存储上接近端到端硬件上限 |
| M6 | 正式发布：文档、安装、错误处理、故障注入、性能测试 | 可作为稳定开源工具使用 |

### 12.4 代码组织（第一版从简）

第一版只用一个可执行项目 + 核心库模块，不拆多个 crate：

```text
qsync/
├── Cargo.toml
├── Cargo.lock
├── README.md
├── LICENSE
├── docs/
│   ├── architecture.md
│   └── protocol.md
├── src/
│   ├── main.rs
│   ├── cli.rs
│   ├── session.rs
│   ├── server.rs
│   ├── scheduler.rs
│   ├── chunk.rs
│   ├── transport/tcp.rs
│   ├── fileio.rs
│   ├── buffer.rs
│   ├── checkpoint.rs
│   ├── checksum.rs
│   └── resource.rs
├── tests/
│   ├── transfer.rs
│   └── resume.rs
└── benches/
    └── transfer.rs
```

等 QUIC、其他平台或其他应用需要复用时，再考虑拆分 crate。

初期依赖控制：

| Crate | 用途 |
|---|---|
| tokio | 网络异步运行时 |
| clap | 命令行 |
| serde / serde_json | SSH 控制消息；meta 用紧凑二进制，不用 JSON |
| blake3 | 帧校验、chunk 哈希、meta 校验 |
| hex | token/transfer_id/bitmap 十六进制编解码 |
| tracing | 日志 |
| anyhow / thiserror | 错误处理 |
| libc 或 rustix | 必要的 Linux 系统接口 |
| bytes | 网络数据帧处理 |

`rustls` 等 TCP TLS 确定进入正式版本时再加；`quinn`、`io-uring`、`crossbeam` 暂不引入。

### 12.5 核心 Rust 接口（示意）

```rust
pub struct Chunk {
    pub id: u64,
    pub offset: u64,
    pub length: u32,
}

impl Scheduler {
    pub fn next_chunk(&self) -> Option<Chunk>;
    pub fn complete(&self, id: u64);
    pub fn retry(&self, id: u64);
}

pub struct TransferConfig {
    pub file_size: u64,
    pub chunk_size: u32,
    pub parallel: usize,
    pub memory_limit: usize,
}

pub async fn run_tcp_sender(
    config: TransferConfig,
    scheduler: Arc<Scheduler>,
) -> Result<()>;

pub async fn run_tcp_receiver(
    config: TransferConfig,
) -> Result<()>;
```

第一版甚至不必设计 `Transport` trait；等真有 QUIC 再根据实际代码提取共同接口。

---

## 13. 需要特别避免的设计陷阱

1. **过度抽象网络传输。** 不要一开始就设计 `TransportFactory`、`TransportProvider`、`ProtocolRegistry`；先把 TCP 写好、测好。
2. **过度设计 checkpoint。** 单文件 + 固定 chunk + bitmap + 批量持久化足够；不要引入数据库、事务日志、分布式状态机。
3. **让异步运行时包办所有事情。** 文件 I/O 走专用阻塞线程；不要为了代码形式统一，把大文件读写硬塞进 Tokio 异步任务。
4. **把 QUIC 当默认正确方向。** QUIC 是可选后端，不是架构基础；LAN 明文场景优先优化多 TCP 连接。
5. **把「多连接」做成固定区间绑定。** 慢连接会拖累整体；要动态领取，但不需要复杂调度器。
6. **把 chunk 大小当 buffer 大小。** 两者分离，buffer 用池化的小块。
7. **每块都 `fdatasync`。** 用批量 checkpoint 摊薄持久化成本，同时定义清楚确认语义。
8. **用全文件哈希做默认指纹。** 大文件会多读一遍；默认用元数据身份 + chunk 哈希，全量校验后续按需加。
9. **忽略源文件在传输中变化。** 必须检测并中止，否则目标文件是新旧数据混合体。
10. **在机械盘上盲目高并发随机写。** v0.1 固定 8 并允许手动调低；按存储类型自动调整留给后续。
11. **覆盖已有目标文件。** 默认拒绝，显式 `--overwrite`。
12. **无限重试。** v0.1 连接失败即中止、重跑续传；若后续加重试，必须设次数上限与退避。

---

## 14. v0.1 已决定与仍待验证

v0.1 已决定（详见 `docs/v0.1-implementation-spec.md`）：

- 不加密、明文 TCP，仅可信局域网。
- 帧级 BLAKE3-256（1 MiB 帧）+ 每 chunk 32 B 哈希写入 meta。
- chunk 默认 16 MiB，可配 4～64 MiB；不为省 meta 加大 chunk。
- buffered I/O；不做 O_DIRECT/io_uring。
- 默认 8 个 worker，固定并行度，手动可调；不做自动探测。
- checkpoint 每 16 MiB 或 100 毫秒；meta 紧凑二进制，末尾 BLAKE3 校验。
- SSH 控制消息用 JSON Lines；finish/result 走 SSH。
- 连接失败不自动重连，重跑命令续传。

仍待 M1/M5 验证：

1. 目标 LAN（1/10/25/40/100GbE）上多 TCP 连接的实际吞吐上限；是否已达到磁盘或网络瓶颈。
2. 最佳连接数、chunk 大小、buffer 数量的实际取值；SSD 与 HDD 是否需要不同默认值。
3. 16 MiB / 100 毫秒 checkpoint 对吞吐与恢复重复量的实际影响（M9 Q5 已实测）。
4. 源文件 inode 在 NFS/overlayfs 等文件系统上的稳定性。
5. 数据端口防火墙策略的常见部署形态；`--port-range` 默认值。
6. 10 TiB 以上 meta 重写放大的实际影响；是否需要 64 MiB chunk 或独立哈希文件。
7. QUIC 在目标 WAN 上是否显著优于多 TCP；TCP+TLS 的 CPU 开销。
8. 最终 rename 后、meta 清理前崩溃的识别方案在目标文件系统上的可靠性。

---

## 15. 参考资料（原文推荐）

- WDT（Meta 开源高性能并行数据传输工具）：<https://github.com/facebook/wdt>。重点研究并行 TCP、buffer、线程模型、数据流水线；公开资料报告特定服务器与网络条件下可达 40GbE 近理论吞吐。
- Quinn（Rust QUIC 实现）：<https://github.com/quinn-rs/quinn>。重点研究多流、连接管理、UDP 缓冲区与 TLS。
- Tokio：<https://docs.rs/tokio/latest/tokio/>。异步运行时与任务调度。
- rustls：<https://github.com/rustls/rustls>。Rust TLS 实现。
- Linux splice/sendfile/io_uring 技术分析：<https://kernel-internals.org/io/splice-sendfile/>。

---

## 附录：原文结构与取舍说明

- 原文第一轮先给出完整技术方案（定位、技术选型、架构、chunk、内存、I/O、断点续传、性能、CLI、协议、错误处理、测试、开发计划、安全、验收标准、决策汇总）。
- 原文第二轮按用户要求收敛为「最小可实现架构」，明确 v0.1 只做 TCP、单文件、单一调度机制，并给出五模块划分、精简 crate 结构、优化顺序与 M1～M6 里程碑。
- 两版之间的主要演进：
  1. 从「TCP + QUIC 双引擎」收敛为「v0.1 只做 TCP，QUIC 可选且不承诺」。
  2. 从「五个 crate」收敛为「单项目 + 模块」。
  3. 从「完整控制消息 + 数据帧」收敛为「SSH stdio 控制 + 数据连接承载 chunk/ACK」。
  4. 从「每个 chunk ACK」收敛为「批量 ACK_COMMIT + 两级持久化状态」。
  5. 强调先做 M1 性能原型，再决定 worker 模型与参数。
- 本文以收敛版为实施口径；完整版中仍有价值的内容（并行度参考表、BDP、NUMA、测试场景、安全边界、参考资料）作为背景保留。
- 原文中的富文本组件（`<box>`、`<grid>`、`<badge>` 等）已转写为普通 Markdown；重复出现的完整方案段落已去重。
