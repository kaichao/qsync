# 接收端写路径优化方案（设计草案）

- **状态**：Phase 0 微基准已完成（2026-12-22）；Phase 1 的 C1
  单写者/写合并原型已实现（2026-12-22，默认行为不变，仅通过原型开关
  启用）。C2 尚未实现，待评审并待启动；除 C1 原型开关外未修改协议、
  meta 布局或默认值。
- **依据**：`experiments/reports/m9-hb-50ge.md` §7.5–§7.7：
  - 已确认通用瓶颈是接收端多个 worker 对同一 inode 的并发 buffered
    `pwrite` 争用，tmpfs 与 NVMe/XFS 都能复现。
  - NVMe 独立节点 8 GiB 单机 loopback：qsync P1/P4/P8/P16 为
    1180.7/1665.5/1847.0/1774.9 MiB/s；接收端 sys CPU 6.67→65.11 s，
    user CPU 基本不变；P16 平均约 14.4 核（绑定 48 逻辑 CPU），不是 CPU
    饱和。
  - 4 GiB 微基准：同文件 `pwrite` T1–T32 约 2.15–2.25 GiB/s，独立文件
    T8/T16 达 14.5–19.6 GiB/s；16 MiB 粒度 `fdatasync` 中位约 4.05 ms/次；
    XFS `fallocate` 近零开销；mmap 低于独立文件 `pwrite`，已移除。
  - Phase 0（§7.7）：NVMe/XFS 上同 inode `O_DIRECT` T1–T16 约
    6.7–7.0 GiB/s，达到独立文件 direct 约 6.6–7.2 GiB/s 水平；16 MiB
    checkpoint `fdatasync` 中位 0.04 ms（XFS）/0.13 ms（ext4）；ext4
    支持直接 I/O，tmpfs 不支持；尾块非对齐直接写返回 `EINVAL`，buffered
    回退与对齐填充+`ftruncate` 均成功。分片 buffered 写入 S=8 可达
    约 15.6 GiB/s，但分片 `fdatasync` 吞吐仅约 3.5–3.9 GiB/s；XFS 合并
    reflink/`copy_file_range` 近零成本，ext4/tmpfs 需真实拷贝和约 2×
    临时空间。

## 1. 目标与边界

**目标**：

- 在保持单普通文件、现有协议和恢复语义的前提下，提高接收端写入本地
  高速存储（NVMe/高速文件系统）的吞吐，并降低并发写导致的 sys CPU。
- 优化必须通用：不针对具体主机、bond、磁盘型号或实验环境硬编码，不做
  运行时自动调参或并行度探测。
- 所有改动必须有实验依据；未通过验证前不改默认值、不改变现有一次性
  server、常驻 server、QUIC/TCP/SSH/SOCKS5 路径的外部行为。

**非目标**：

- 不做目录/多文件传输、压缩、去重、增量同步或目标文件格式变化。
- 不改帧格式、控制协议、chunk_size 默认值、checkpoint 默认值、`auto`
  策略或 QUIC 多连接默认值。
- 不重新采用 mmap 写路径；不恢复 tmpfs/ramfs 专用门控。
- 不在本方案中启动 50GE WAN、LAG 策略扩展、多常驻 server 并发或 NVMe
  存储到存储完整矩阵。

## 2. 当前实现与必须保持的不变量

当前接收端核心路径（`crates/qsync-core/src/transfer/receiver.rs`）：

- `Receiver::prepare` 创建/打开单个 `.qsync.part`，`preallocate` 预留
  文件长度，`fsync` 后原子写入 `.qsync.meta`。
- 每个数据连接一个 worker；worker 读取 1 MiB 帧、校验帧 checksum、更新
  chunk BLAKE3，并通过 `write_all_at` 对共享的 `Arc<File>` 执行
  `pwrite`。所有 worker 并发写同一个 `.part` inode。
- 主循环中的 commit coordinator 在满足 `checkpoint_bytes`、
  `checkpoint_interval`、worker 空闲或完成时收集 pending chunk，按
  `fdatasync(.part)` → 更新 bitmap/hash → 原子持久化 `.meta` →
  发送 `ACK_COMMIT` 的顺序提交；worker 登记 pending 后可继续处理下一
  chunk，因此 commit 等待与下一 chunk 已重叠。
- `finish` 校验完整 bitmap，`fsync(.part)` → rename 到目标文件 → fsync
  目录 → 删除 `.meta` → fsync 目录；无 `--overwrite` 时使用
  `renameat2(RENAME_NOREPLACE)`，老内核回退 `hard_link` + `unlink`。
- `.part`/`.meta` 的损坏、尺寸不符和源身份不匹配必须继续按现有规则
  拒绝或要求 `--overwrite`；续传依赖 meta 的 `transfer_id`、源身份、
  bitmap 和 chunk hash。

**必须保持的不变量**：

1. `ACK_COMMIT` 之前，该 chunk 的数据、bitmap/hash 和 meta 必须已经按
   顺序持久化；不能因为写路径改变而提前 ACK。
2. 已提交 chunk 重复到达时仍幂等：不重新写入数据，仍返回 ACK。
3. 未提交 chunk 的数据即使部分写入，崩溃后也只能重新接收，不能被
   bitmap 当作已提交；最终 `finish` 只有在全部 chunk 已提交且 `.part`
   完整持久化后才能 rename 发布。
4. 内存有界：不持有整个 chunk 或整个文件；若引入队列/缓冲区，必须计入
   `MemoryBudget` 并保持固定上限。
5. 单文件目标和 sidecar 清理：任何新增临时文件都必须在成功、取消、
   `--overwrite` 和错误清理路径中有明确去向，不留下隐藏 sidecar。
6. 现有 `.part`/`.meta` 格式和已有传输的续传行为尽量保持兼容；若必须
   改 meta 布局或恢复语义，需要同步修改
   `docs/v0.1-implementation-spec.md`、测试和实验报告。

## 3. 候选方案对比

### C0：保持现状（当前 buffered `pwrite` 同文件）

- **优点**：实现简单、meta 和恢复语义最稳定；在慢盘/tmpfs 小并发下
  已足够；无额外临时空间和最终合并成本。
- **限制**：NVMe/XFS 上同 inode 写入平台约 2.2 GiB/s，继续增加
  `parallel` 主要增加 sys CPU，P16 已略低于 P8；无法利用多文件并行写
  的存储带宽。
- **结论**：作为基线、回退路径和 P1/小文件默认路径保留。

### C1：单写者 / 写合并（不改文件布局）

- 由一个专用写线程或每 inode 写队列串行执行 `pwrite`，worker 仅提交
  帧偏移和数据；可进一步把多个帧合并后写入，减少 syscall 与锁竞争。
- **收益**：可能显著降低 P16 的 sys CPU 和上下文切换，改善尾延迟；
  不增加临时文件、meta 或恢复语义不变。
- **限制**：微基准显示单线程同文件本身约 2.25 GiB/s，T1 已接近
  2.2–2.25 GiB/s 平台；仅减少并发度未必突破该平台，最多接近该上限。
  若用额外缓冲区合并，需要计入内存预算和拷贝成本。
- **结论**：可作为低成本候选或 C3 的 fallback；单独使用预计不能解决
  高速存储的吞吐上限。
- **原型实现（2026-12-22）**：`ReceiverWriteMode::SingleWriter` 仅通过
  server 原型环境变量 `QSYNC_WRITE_MODE=c1` 启用，默认 `Buffered`；
  仅在 `parallel > 1` 且多 chunk 时生效，P1/单 chunk 保持 C0。独立
  writer 线程串行执行 `write_all_at`；每个 worker 最多 4 帧在途，队列
  上限为 `parallel × 4` 个帧槽位，writer 按批按 offset 排序并将连续帧
  合并为一次写入（每批最多 4 MiB），固定额外内存由
  `single_writer_overhead` 计入 server 的 `MemoryBudget` 检查。worker
  在 `finish_chunk` 前等待该 chunk 所有写完成，保持
  `fdatasync → meta → ACK_COMMIT` 顺序；写入错误向等待的 worker 传播
  并中止提交。C0 路径不变。单元测试和 C1 loopback（多连接、多 chunk、
  非对齐尾部、重复/续传）已通过；尚未在独立 NVMe 节点做 C1 A/B。

### C2：同 inode 直接 I/O / 对齐写入（Phase 0 通过，优先原型候选）

- 试探在预分配 `.part` 上使用 `O_DIRECT`（或等价的对齐直接写）能否
  让多个 worker 对同一 inode 的不同偏移并行扩展，而不经过当前
  buffered `pwrite` 的争用路径；不改变文件布局和 meta。
- **优点**：若有效，改动集中在写路径和缓冲对齐，无需分片文件、合并
  空间或恢复语义变化，是复杂度最低的理想方案。
- **风险/未知**：
  - 旧实验在慢盘上单流 `O_DIRECT` 仅约 134 MB/s，远低于 buffered；
    Phase 0 已补 NVMe 数据（见下方结果），但慢盘/其他 FS 的兼容性
    仍需在 Phase 1/2 评估。
  - 文件长度、chunk 长度和末尾 chunk 可能不对齐；对齐缓冲会增加内存和
    拷贝；`O_DIRECT` 在 tmpfs、部分网络/虚拟文件系统和老内核上支持不一致。
  - 仍要满足 `fdatasync`→meta→ACK 的顺序；直接 I/O 不等于跳过持久化。
- **结论**：先做小规模机制微基准，不应直接进入产品代码。只有证实
  NVMe/XFS 同文件多线程直接写能接近独立文件扩展性且无兼容性回退时，
  才优先考虑 C2。
- **Phase 0 结果（2026-12-22）**：机制门槛通过。同 inode `O_DIRECT`
  T1–T16 约 6.7–7.0 GiB/s，与独立文件 direct 的约 6.6–7.2 GiB/s
  同一水平，sys CPU 从 buffered T16 的 25.73 s 降至 0.29 s；16 MiB
  checkpoint `fdatasync` 中位 0.04 ms（XFS）/0.13 ms（ext4）。尾块原生
  直接写返回 `EINVAL`，buffered 回退和对齐填充+`ftruncate` 均成功；
  ext4 支持直接 I/O；tmpfs `open(O_DIRECT)` 返回 `EINVAL`，需要回退到
  C0 buffered。

### C3：多分片暂存 + 最终原子合并（回退候选）

写入阶段使用固定数量的分片文件并行写，完成后合并为单个 `.qsync.part`
再按现有 `finish` 发布。

- **文件布局**：
  - 新增固定数量 `S` 个分片 sidecar（初值建议 4 或 8，Phase 0 定），
    命名如 `<dest>.qsync.part.shard.<index>`；新传输不使用单个 `.part`
    作为写入目标，直到最终合并阶段。
  - `chunk_id` 到分片的映射确定：`shard = chunk_id % S`，分片内槽位
    `slot = chunk_id / S`，分片偏移 `slot * chunk_size`。每个分片总字节数
    等于其承载 chunk 长度之和，所有分片预分配总和约等于 `file_size`
    （无重复数据空间，只有少量尾部对齐开销）。
  - 兼容性：meta 布局不记录分片数；续传时通过现存分片文件数量和长度
    识别并沿用，校验不合法则拒绝并要求 `--overwrite`。旧版 qsync 看到
    meta 但没有 `.part` 会按既有规则拒绝，不会误发布不完整文件。
- **写出路径**：
  - worker 解码并校验帧后，根据 `chunk_id` 定位分片；每个分片文件由
    一个 `Mutex<File>` 保护（或单写者队列），同一分片内串行写、不同
    分片可并行写，避免多个 worker 同时写同一个 inode。
  - 写帧仍直接使用 worker 已校验的 1 MiB 帧缓冲，先不引入额外大缓冲；
    保持每 worker 固定内存。验证 `Mutex` 锁等待和分片映射是否造成新的
    热点（若需要再评估每分片单写者队列）。
- **checkpoint/commit**：
  - worker 写完 chunk 后仍登记 pending；commit coordinator 对 pending 涉及
    的所有分片执行 `fdatasync`，再按原顺序更新 bitmap/hash、原子写 meta、
    发送 `ACK_COMMIT`。分片清理/合并前 meta 仍是唯一提交依据。
  - 多个分片的 `fdatasync` 次数和延迟需实测；若明显高于单文件，需要
    记录并与 C0 对比，不能牺牲 ACK 持久化顺序。
- **最终合并**：
  - 所有 chunk 提交完成后，创建 `<dest>.qsync.merge` 临时文件，按 chunk
    顺序把分片内对应数据写到最终偏移：
    1. 首选 reflink 范围克隆（Linux `FICLONERANGE`，仅目标文件系统支持
       时），避免数据拷贝和额外空间；对齐尾部 chunk 必要时回退普通拷贝；
    2. 不支持时回退 `copy_file_range` 或固定小缓冲 `pread`/`pwrite`
       顺序合并；内存仍保持固定。
  - 合并文件完整 `fsync` 并持久化目录项后，原子 rename 为 `.qsync.part`
    （或已有的受控中间名），再交给现有 `finish` 执行 `fsync(.part)` →
    rename 到目标 → fsync 目录 → 删除 meta/分片 → fsync 目录。
  - 分片文件在目标文件成功发布且 meta 删除路径中清理；崩溃残局必须
    可恢复或安全拒绝，不能把未完成合并的 `.qsync.merge` 当作 `.part`。
- **代价/风险**：
  - 写入阶段临时空间为 `file_size`；非 reflink 合并时峰值约 2×
    `file_size`，磁盘空间不足必须干净失败并保留可恢复分片/meta。
  - XFS/Btrfs 可能支持 reflink，ext4/tmpfs 通常不支持；无 reflink 时
    8 GiB 合并拷贝耗时可能抵消部分收益，必须在目标环境实测。
  - 新增分片/合并文件的生命周期、`--overwrite` 清理、旧 `.part` 续传
    兼容和多个崩溃窗口测试；实现复杂度高于 C1/C2。
- **Phase 0 结果（2026-12-22）**：S=4/8 分片 buffered 写入在 P8/P16
  可达约 8.5/15.6 GiB/s（S=8 时 frame/chunk 锁吞吐接近，P16 锁等待
  上升）；但顺序 `fdatasync` 同步 1/4/8 个分片时 checkpoint 中位仍约
  4.1–4.5 ms（16 MiB 摊到多分片）或随分片数近似线性（每分片 16 MiB 时
  K=8 约 33.4 ms），同步吞吐约 3.5–3.9 GiB/s，会限制端到端持续吞吐。
  XFS 上 8 GiB reflink/`copy_file_range` 合并约 6–14 ms、额外空间约
  12 KiB；ext4/tmpfs 无 reflink，合并需真实拷贝且额外约 `file_size`
  空间。

### C4：不采用的调整

- mmap：NVMe 上仍低于独立文件 pwrite，普通磁盘回退；不重新采用。
- sparse/ftruncate：XFS 上 sparse 与预分配接近，tmpfs/普通磁盘已有
  反例；保留预分配。
- checkpoint 阈值/轮询调参：现有 commit 流水线已重叠等待；单机单次
  数据不足以改默认值，且属于参数调优而非写路径架构优化。
- 仅调整 `parallel` 默认值：NVMe 上 P8→P16 已平台/回落，不解决写
  争用；属于自动/经验调参，违反不做运行时自适应调参的边界。

## 4. 推荐路线与验证门槛

### Phase 0：先做机制与合并微基准（已完成，2026-12-22，不改产品代码）

在独立 NVMe 节点（与 §7.6 同类）补充以下最小实验，结果写入报告 §7.7
后再决定实现候选：

1. **同 inode 直接 I/O 探测**：4 GiB 预分配文件，buffered 同文件、
   `O_DIRECT` 同文件、独立文件 shard 三组 T1/4/8/16 对比；同时记录
   sys/user CPU、尾 chunk 对齐处理和 `fdatasync` 语义。
2. **分片写入与提交**：S=4/8 分片、按 `chunk_id % S` 分配、per-shard
   锁/队列，测试 P1/P4/P8/P16 的实际写吞吐和锁等待；测量每个
   checkpoint 涉及 1/4/8 个分片时的 `fdatasync` 中位/总耗时。
3. **最终合并**：8 GiB 分片合并到单文件，分别测试 reflink
   (`FICLONERANGE`)、`copy_file_range` 和普通 `pread`/`pwrite` 的
   吞吐、额外空间、FS 支持（XFS/ext4/tmpfs）及失败回退。
4. **判定**：
   - 若 C2 在 NVMe 上多线程同文件直接写可接近独立文件扩展性，且末尾
     对齐、tmpfs/ext4 兼容和 `fdatasync` 都能满足，优先实现 C2；
   - 否则进入 C3 原型；若 C3 的合并成本（含无 reflink 回退）使端到端
     吞吐提升小于目标门槛或空间风险不可接受，则停止并记录负结果，保留
     C0/C1。

**Phase 0 执行结果（2026-12-22）**：

- 同 inode `O_DIRECT` 通过机制门槛：4 GiB T1/4/8/16 约
  7058.5/6942.6/6860.1/7144.0 MiB/s，独立文件 direct 约
  7320.4/6964.1/6801.9/6996.0 MiB/s；同 inode buffered 约
  2212–2313 MiB/s。同文件 4 GiB 末尾 `fdatasync` 约 0.08–0.13 ms；
  1 GiB、16 MiB 粒度 `fdatasync` 中位 XFS direct 0.038–0.048 ms vs
  buffered 4.022–4.031 ms，ext4 direct 0.130–0.134 ms vs buffered
  5.969–6.026 ms。
- 尾块与 FS 兼容：XFS/ext4 支持 `O_DIRECT`；非对齐尾块直接写返回
  `EINVAL`，buffered 回退和对齐填充+`ftruncate` 均校验通过；tmpfs
  `open(O_DIRECT)` 返回 `EINVAL`，需回退 C0 buffered。
- 分片写入/提交：S=8 buffered 写入约 15.6 GiB/s，但 `fdatasync` 吞吐
  约 3.5–3.9 GiB/s；S=4 约 8.5 GiB/s。合并：XFS 8 GiB
  reflink/`copy_file_range` 约 6/14 ms、额外约 12 KiB，plain 约 6.4 s
  且额外 8 GiB；ext4/tmpfs 128 MiB 上 reflink 均 `EOPNOTSUPP`，`auto`
  回退到 `copy_file_range` 成功，plain 也可用。
- **判定**：优先进入 Phase 1 的 C2 原型（同 inode 对齐直接 I/O +
  不支持/尾块回退）；C3 保留为回退候选。尚未修改产品代码、协议、
  meta 或默认值。raw 见
  `experiments/results/m9-write-path-phase0-20261222/`。

### Phase 1：原型实现（C1 已完成，C2/C3 待实现；默认行为不变，先用于 A/B）

- **C1 原型（2026-12-22）**：已新增 `ReceiverWriteMode` 和独立单写者
  组件，默认仍为 C0；server 通过 `QSYNC_WRITE_MODE=c1` 启用，见 §3 C1。
  `cargo fmt --all -- --check`、workspace clippy 和测试通过；尚未做
  NVMe A/B，不修改默认值。
- 建议的内部接口边界（实现时再定）：
  - 接收端写后端枚举/组件，封装 `write_frame`、`sync_pending`、
    `finish_merge`/`cleanup`；`Receiver::prepare` 根据已有 `.part` 或
    `.qsync.part.shard.*` 识别续传模式；新传输初期仅对
    `parallel > 1` 且多 chunk 的传输启用候选，P1/单 chunk 保持 C0。
  - 保持 `Receiver::config`、协议、meta 格式和 `finish` 外部语义不变。
  - 合并 reflink/拷贝失败时回退普通拷贝；所有失败路径保留原始
    meta/分片供续传或明确报错，不自动删除可恢复数据。
- 先不增加用户侧默认行为变化；原型通过测试/实验开关对比，确认收益后
  再决定默认启用、保留显式选项或回退。

### Phase 2：A/B 与崩溃/兼容性验证

**功能/回归**：

- `cargo fmt --all -- --check`、clippy、`cargo test --workspace`、
  `crates/qsync/tests/e2e.rs` 全部通过（含真实二进制、多连接、
  kill -9 续传、`.part` 完整但未 rename、rename 后残留 meta、常驻
  server、SSH/SOCKS5/QUIC 路径）。
- 新增覆盖：分片映射与最后一 chunk、重复 chunk 幂等、meta 恢复后只
  重收未提交 chunk、无 reflink/拷贝回退、`--overwrite` 清理分片与
  合并临时文件、ENOSPC 失败、分片数量/大小不合法的拒绝路径。
- 崩溃窗口至少覆盖：传输中 kill -9、合并中 kill -9、合并完成
  rename `.part` 后 kill -9、目标 rename 后删除 meta/分片前 kill -9；
  每个场景重跑后 size/SHA-256 一致、无 sidecar 残留。

**性能门槛（在同类 NVMe 节点、8 GiB loopback）**：

- 包含最终合并的端到端 P8/P16 相比当前 1847.0/1774.9 MiB/s 有显著
  提升（建议先定门槛：至少 +30% 且达到 2.5 GiB/s 以上；若 Phase 0
  证明合并占主导则停止）；
- P1 不劣于现状（预期保持 C0），commit/fdatasync 不增加阻塞或内存
  不超预算，接收端 sys CPU 每 GiB 下降；
- 现有慢盘 ext4 8 GiB 与 tmpfs 路径无回退（建议不超过 ±5%，否则保留
  回退路径），且目标 FS 的 reflink/拷贝合并行为有明确测试数据；
- 所有正式 A/B 必须同时记录 wall、qsync 速率、客户端/服务端
  user/sys CPU、合并耗时、临时空间峰值和 SHA/续传结果。

### Phase 3：默认路径决策

只有同时满足功能正确性、崩溃/续传验证、目标环境收益且无跨环境明显
回退后，才决定是否默认启用候选写路径。若收益只存在于特定文件系统或
环境，应保留 C0 作为回退或作为显式选择，不基于单次测量修改默认值；
实现落地时同步更新 `docs/v0.1-implementation-spec.md`（sidecar/恢复语义
如有变化）、`docs/roadmap.md`、实验报告和 `AGENTS.md`。

## 5. 待确认问题

- **已由 Phase 0 回答（2026-12-22）**：NVMe/XFS 上同 inode `O_DIRECT`
  T1–T16 达到独立文件 direct 水平（约 6.7–7.0 GiB/s），16 MiB
  checkpoint `fdatasync` 中位 0.04 ms（XFS）/0.13 ms（ext4）；ext4
  支持直接 I/O；tmpfs 不支持；尾块非对齐直接写返回 `EINVAL`，两条
  回退均成功。
- C2 的回退策略：tmpfs/不支持直接 I/O 的文件系统需回退 C0；旧慢盘上
  `O_DIRECT` 可能明显慢于 buffered 的历史风险如何避免（显式选项、
  文件系统能力判断或其它不引入运行时自动调参的方案），需在 Phase 1
  前明确。
- 尾块处理选择：buffered fd 回退 vs 对齐填充后 `ftruncate`（二者在
  Phase 0 均校验通过）；以及每 worker 固定对齐帧缓冲的内存/拷贝实现，
  必须保持内存有界。
- 目标文件系统分布：生产环境是否以 XFS/Btrfs（可能有 reflink）为主，
  还是 ext4/网络文件系统占多数；这决定 C3 拷贝合并代价是否可接受。
- 可接受的最大临时空间（是否允许无 reflink 时约 2× `file_size`）。
- 是否接受为 C3 增加显式用户选项，或要求全自动但安全回退；当前原则
  是不做运行时自动调参，需在实现前明确。

## 6. 相关文档

- 实验证据：`experiments/reports/m9-hb-50ge.md` §7.3–§7.6。
- 恢复与 meta 语义：`docs/v0.1-implementation-spec.md` §8/§9。
- 当前决策与暂不启动项：`docs/roadmap.md` §7、§10.5。
