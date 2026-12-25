# 接收端写路径优化方案（设计草案）

- **状态**：Phase 0 微基准已完成（2026-12-22）；Phase 1 的 C1
  单写者/写合并原型在 50GE tmpfs A/B 回退 38.7%–46.7%（2026-12-23），
  已按“不进入默认路径”的结论于 2026-12-25 移除。C2 同 inode 对齐
  `O_DIRECT` 原型完成 NVMe XFS/ext4 A/B 及 50GE tmpfs 回退回归
  （2026-12-23）：XFS 提升 276.7%–291.5%、ext4 提升 174.1%–198.1%，
  P1 基本不变，tmpfs 自动回退 C0 且无可见退化，SHA/续传/direct fd
  验证通过。2026-12-25 C2 产品化为显式 `--write-mode buffered|direct`
  （默认仍 buffered），移除 `QSYNC_WRITE_MODE` 原型环境变量和 C1 代码；
  协议、meta 布局与默认值未变，C3 不启动。commit 等待流水线在 2026-12-25
  独立 NVMe 真实磁盘 A/B 验证通过：buffered 模式 XFS +35.3%、ext4
  +12.6%，direct 模式基本无差异（0.0%/+0.7%）；保留当前流水线（报告
  §7.20）。
- **依据**：`experiments/reports/m9-hb-50ge.md` §7.5–§7.9：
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
  - C1 50GE tmpfs A/B（§7.8）：32 GiB、P4/P8/P16/P32 正向 + REV P8，
    相对同一二进制的默认 buffered 路径回退 38.7%–46.7%；吞吐不随并行
    度扩展，接收端 P16/P32 sys CPU 下降但 user CPU 上升；全部测量
    `rc=0`、size/SHA 通过。结论：C1 不进入默认路径，不优先调优。
  - C2 原型 A/B（§7.9）：8 GiB loopback，NVMe/XFS P4/P8/P16 由
    1703.8/1822.4/1748.6 升至 6418.0/6962.7/6846.5 MiB/s；NVMe/ext4
    由 1204.8/1223.2/1123.8 升至 3365.3/3353.1/3350.4 MiB/s；P1
    1147.2→1150.6；接收端 sys CPU 大幅下降；XFS/ext4 `kill -9` 续传、
    SHA、无 sidecar 和 direct fd 通过；50GE tmpfs 8 GiB 自动回退 C0，
    与 buffered 差异 -0.3%–+1.2%。结论：C2 原型在已测 NVMe 环境显著
    正收益且 tmpfs 无回退，保留 opt-in，默认未改。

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
  非对齐尾部、重复/续传）已通过。
- **50GE tmpfs A/B（2026-12-23，负结果）**：同一静态 musl 二进制
  （HEAD `d1066f4`）分别以默认 buffered 和 `QSYNC_WRITE_MODE=c1` 运行
  32 GiB tmpfs 测试（TCP，P4/P8/P16/P32 正向 + REV P8，各 warmup 1 +
  measured 3，run1 SHA-256，bond 均衡生效）。全部 `rc=0`/size/SHA 通过，
  但 C1 中位数相对 buffered 回退 38.7%–46.7%：正向 C1 为
  1592–1853 MiB/s（buffered 2598–3328 MiB/s），REV P8 为 1259 MiB/s
  （buffered 2362 MiB/s）。接收端 P16/P32 sys CPU 虽由
  100.2/119.0 s 降至 66.2/66.6 s，但 user CPU 由 10.5–11.5 s 升至
  16.9–20.7 s，RSS 约 40 MiB→175 MiB，且吞吐不随并行度扩展；推测单写
  者串行化及额外复制/队列开销成为主要瓶颈（未做逐项 profiling）。未做
  NVMe A/B；tmpfs 不支持 `O_DIRECT`，该结果不代表 C2。raw 见
  `experiments/results/m9-hb-50ge-c1-20261223/`。结论：C1 不进入默认
  路径，不优先继续调优；C2 随后实现并验证，见下。

### C2：同 inode 直接 I/O / 对齐写入（Phase 0 通过，原型已实现并验证）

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
- **原型实现（2026-12-23）**：`ReceiverWriteMode::Direct` 仅通过
  server 原型环境变量 `QSYNC_WRITE_MODE=c2` 启用，默认仍 `Buffered`；
  仅 `parallel > 1`、多 chunk 且传输未完成时生效，P1/单 chunk 保持 C0。
  保留原 buffered fd，并对同一预分配 `.part` 另开 `O_DIRECT` fd；每个
  worker 持有 1 MiB、4096 对齐固定缓冲，复制 payload 后仅对 offset 和
  长度均 4096 对齐的帧直接写，非对齐尾块走 buffered fd。`open` 返回
  `EINVAL`/`EOPNOTSUPP`/`ENOSYS` 时回退 C0；运行中 direct 写返回这些
  错误时置降级标志并用 buffered 重试当前帧。新增
  `direct_io_overhead(parallel) = parallel × 1 MiB` 计入 server 的
  `MemoryBudget`。协议、`.part`/`.meta` 布局、
  `fdatasync → bitmap/meta → ACK_COMMIT` 顺序和 `finish`/续传语义未变。
  `cargo fmt --all -- --check`、workspace clippy `-D warnings`、
  `cargo test --workspace`（215 个测试）通过；loopback/单测覆盖对齐
  缓冲、对齐判定、unsupported 分类、Direct 多连接/多 chunk/尾块、
  重复 chunk 幂等、续传和 tmpfs 回退。
- **NVMe A/B 与 50GE tmpfs 回退回归（2026-12-23）**：同一静态 musl
  二进制（SHA-256 `d3fc59a3...`）对比默认 buffered 与
  `QSYNC_WRITE_MODE=c2`，8 GiB 非周期随机 tmpfs 源、单机 loopback、
  warmup 1 + measured 3、run1 SHA-256。NVMe/XFS（2×NVMe RAID0）：
  P4/P8/P16 由 1703.8/1822.4/1748.6 升至 6418.0/6962.7/6846.5 MiB/s
  （+276.7%/+282.0%/+291.5%），P1 1147.2→1150.6；接收端 sys CPU P16
  67.60→2.26 s，server RSS HWM 增加约 parallel×1 MiB。同节点
  NVMe/ext4（2×NVMe RAID1）：P4/P8/P16 由 1204.8/1223.2/1123.8 升至
  3365.3/3353.1/3350.4 MiB/s（+179.3%/+174.1%/+198.1%），P16 sys CPU
  102.68→3.51 s；ext4 C2 约 3.35 GiB/s 且 P4–P16 持平，低于 XFS。
  XFS/ext4 全部运行 `rc=0`/size 通过、无 sidecar、run1 SHA 通过，C2
  warmup 通过 `/proc/<pid>/fdinfo` 确认存在 `O_DIRECT` fd；C2 P8
  `kill -9` 后续传分别跳过已提交 112/59 chunks，SHA/无 sidecar/direct
  fd 均通过。50GE tmpfs 8 GiB（FWD P4/P8/P16 + REV P8）中 C2 自动回退
  C0，与 buffered 差异 -0.3%–+1.2%，全部 `rc=0`/size/SHA 通过。
  raw 见 `experiments/results/m9-nvme-c2-20261223/`、
  `experiments/results/m9-nvme-c2-ext4-20261223/` 和
  `experiments/results/m9-hb-50ge-c2-regress-20261223/`。结论：C2
  原型在已测 NVMe/XFS、ext4 显著正收益，P1 不变，tmpfs 回退无可见
  退化；当时保留 opt-in、默认仍 `Buffered`。2026-12-25 已产品化为显式
  `--write-mode direct`（默认仍 buffered），慢盘/网络文件系统兼容仍
  属显式选择注意事项，不做自动默认化。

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
- **C2 产品化（2026-12-25）**：`QSYNC_WRITE_MODE` 原型开关替换为正式
  CLI `--write-mode buffered|direct`（默认 buffered）；`send
  --write-mode direct` 透传一次性 server，常驻 server 在启动时固定且
  `send --server-socket` 拒绝非默认值。接收端按请求模式记录实际生效值，
  回退 buffered 时告警。C1 单写者原型和 `QSYNC_WRITE_MODE` 已移除，
  C3 不启动。产品路径端到端小验证与归档见
  `experiments/reports/m9-hb-50ge.md` §7.19。

### Phase 1：原型实现与 C2 产品化（C1 已移除；默认 buffered 不变）

- **C1 原型（2026-12-22，2026-12-23 A/B 负结果，2026-12-25 移除）**：
  50GE tmpfs 32 GiB A/B 回退 38.7%–46.7%，不进入默认路径；原型代码、
  `RECEIVER_SINGLE_WRITER_*` 常量、`single_writer_overhead` 和测试随后
  移除，`ReceiverWriteMode` 仅保留 `Buffered`/`Direct`。
- **C2 原型（2026-12-23）**：新增 `ReceiverWriteMode::Direct` 和同 inode
  对齐直接 I/O 写路径；NVMe/XFS A/B 提升 276.7%–291.5%，NVMe/ext4
  提升 174.1%–198.1%，P1 不变；50GE tmpfs 自动回退 C0 且无可见退化；
  XFS/ext4 `kill -9` 续传、SHA、无 sidecar 和 direct fd 通过。
- **C2 产品化（2026-12-25）**：
  - CLI：`qsync send` 和 `qsync server` 新增 `--write-mode
    buffered|direct`，默认 `buffered`；`send --write-mode direct` 仅向
    一次性 server 的远端命令追加 `--write-mode direct`（默认值不写，
    保持旧远端兼容）；`send --server-socket` 拒绝非默认写模式，常驻
    server 通过 `server --start ... --write-mode direct` 启动时固定并
    转发给 detached 子进程。
  - 接收端：`Receiver` 保留对齐直接写、尾块回退和运行时降级；移除
    `QSYNC_WRITE_MODE` 环境变量、C1 单写者组件（`QueuedWriter` 等）及
    资源常量；`ReceiverStats.write_mode` 报告实际生效模式；server 日志
    记录 `requested_write_mode`/`effective_write_mode`，请求 `direct`
    但最终为 `buffered` 时告警。
  - 不变量：`.part`/`.meta` 布局、帧格式、`fdatasync → bitmap/meta →
    ACK_COMMIT` 顺序、`finish`/续传语义和 `--memory-limit` 预算检查
    （`direct_io_overhead` 仅在 `Direct` 时计入）保持不变。
- 后续 C3 及写后端的内部接口边界（实现时再定）：
  - 接收端写后端枚举/组件，封装 `write_frame`、`sync_pending`、
    `finish_merge`/`cleanup`；`Receiver::prepare` 根据已有 `.part` 或
    `.qsync.part.shard.*` 识别续传模式；新传输初期仅对
    `parallel > 1` 且多 chunk 的传输启用候选，P1/单 chunk 保持 C0。
  - 保持 `Receiver::config`、协议、meta 格式和 `finish` 外部语义不变。
  - 合并 reflink/拷贝失败时回退普通拷贝；所有失败路径保留原始
    meta/分片供续传或明确报错，不自动删除可恢复数据。
- 默认行为不变；C2 通过显式 `--write-mode direct` 选用，确认跨环境收益
  后再考虑默认启用。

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
- **C2 决策（2026-12-25）**：C2 以显式 CLI `--write-mode direct` 产品化，
  默认仍 `buffered`。已测 NVMe/XFS、NVMe/ext4 正收益，P1 不变，tmpfs
  自动回退 buffered 无可见退化，SHA/续传/清理通过；慢盘（历史单流
  `O_DIRECT` 约 134 MB/s）或网络/虚拟文件系统接受 `O_DIRECT` 却更慢的
  风险尚未覆盖，因此不默认启用、不做运行时自动探测，用户显式选择前需
  自行验证目标存储。C1 已移除，C3 不启动。产品路径验证见报告 §7.19。
- **commit 流水线决策（2026-12-25）**：2026-12-22 原型保留在默认
  `receiver.rs` 路径；独立 NVMe 8 GiB A/B（XFS/ext4、P8、
  buffered/direct，current vs 同一 HEAD 关闭流水线 control）显示
  buffered 收益 XFS +35.3%、ext4 +12.6%，direct 无显著差异
  （0.0%/+0.7%），全部 32 行通过、SHA 与 direct fd 检查通过。保留
  流水线，不回退、不调 checkpoint 默认值；见报告 §7.20。

## 5. 待确认问题

- **已由 Phase 0 回答（2026-12-22）**：NVMe/XFS 上同 inode `O_DIRECT`
  T1–T16 达到独立文件 direct 水平（约 6.7–7.0 GiB/s），16 MiB
  checkpoint `fdatasync` 中位 0.04 ms（XFS）/0.13 ms（ext4）；ext4
  支持直接 I/O；tmpfs 不支持；尾块非对齐直接写返回 `EINVAL`，两条
  回退均成功。
- **已由 50GE tmpfs A/B 回答（2026-12-23）**：C1 单写者/写合并相对
  buffered 回退 38.7%–46.7%，不进入默认路径、不优先调优；C2 原型
  验证结果见 §3 C2 与上条。
- **已由 C2 原型/产品化回答（2026-12-23，2026-12-25）**：`open` 返回
  `EINVAL`/`EOPNOTSUPP`/`ENOSYS` 时自动回退 buffered，运行中 direct 写返回
  这些错误时降级并用 buffered 重试；尾块等非 4096 对齐帧走 buffered fd；
  每 worker 一个 1 MiB 对齐缓冲并计入 `direct_io_overhead`。产品通过
  `--write-mode direct` 显式启用（默认 buffered），未做慢盘运行时探测；
  旧慢盘/NFS 等接受 `O_DIRECT` 却更慢的风险保留为显式选择的注意事项。
- 目标文件系统分布：生产环境是否以 XFS/Btrfs（可能有 reflink）为主，
  还是 ext4/网络文件系统占多数；这决定 C3 拷贝合并代价是否可接受。
- 可接受的最大临时空间（是否允许无 reflink 时约 2× `file_size`）。
- 是否接受为 C3 增加显式用户选项，或要求全自动但安全回退；当前原则
  是不做运行时自动调参，需在实现前明确。

## 6. 相关文档

- 实验证据：`experiments/reports/m9-hb-50ge.md` §7.3–§7.9。
- 恢复与 meta 语义：`docs/v0.1-implementation-spec.md` §8/§9。
- 当前决策与暂不启动项：`docs/roadmap.md` §7、§10.5。
