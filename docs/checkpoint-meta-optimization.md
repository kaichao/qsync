# checkpoint/meta 持久化优化设计

- **状态**：实现完成（2027-01-02）；`qsync-core` meta v2 快照/增量日志/压缩、
  v1 兼容迁移、尾部恢复和 `idle_workers` 宽限期已落地，fmt/clippy/workspace
  测试通过；50GE/LAN 性能回归与 NFS 实机烟测待执行。未修改控制协议、帧格式、
  CLI 参数或默认值。
- **目标**：消除 checkpoint 时全量重写 `.meta` 的写放大和 CPU/内存拷贝开销，
  并修正 `idle_workers` 过早触发提交的语义问题；在本地磁盘、NVMe、tmpfs、
  NFS、共享文件系统和容器内行为一致，覆盖 TCP/QUIC、SSH 隧道、SOCKS5、
  常驻 server 和 `qsync receive`，对 50GE 等高带宽大文件场景同样有效。
- **非目标**：把 meta 放到 `/dev/shm` 或其他非目标文件系统；改变 chunk/
  checkpoint 默认值；改变 `fdatasync(.part) → meta 持久化 → ACK_COMMIT`
  顺序；修改协议 v3、56 B 帧、chunk 哈希或续传身份校验；按文件系统/网卡/
  环境分支做特殊优化；自动探测并调整并行度、chunk 大小或 inflight；改变
  同一目标只允许单会话并发写入的既有约束。

## 1. 背景与问题

### 1.1 当前路径

`qsync-core` 的接收端把以下文件都放在目标文件同目录（`receiver.rs` 的
`Receiver::prepare`）：

```text
<dest>.qsync.part
<dest>.qsync.meta
<dest>.qsync.meta.tmp   # 仅原子更新瞬间存在
```

每次 checkpoint（由 `--checkpoint-bytes`、`--checkpoint-interval`、
`idle_workers`、`is_done` 或强制提交触发）在 `fdatasync(.part)` 之后都会：

1. 克隆完整 `TransferMeta`（含全部 chunk hash）；
2. 用 `TransferMeta::encode()` 生成完整 `.meta`；
3. 写 `.meta.tmp`、`fsync`、`rename` 覆盖 `.meta`、`fsync(父目录)`；
4. 更新内存 meta 并发送 `ACK_COMMIT`。

meta 布局见 `docs/v0.1-implementation-spec.md` §8.2：88 B 头 + bitmap +
`32 B × chunk_count` 哈希 + 32 B BLAKE3 校验。其大小随**整个文件**的 chunk
数增长，而不是随本批新提交数据增长。

### 1.2 写放大与通用影响

设：

```text
snapshot_len ≈ 88 + ceil(chunk_count / 8) + 32 × chunk_count + 32
chunk_count  ≈ file_size / chunk_size
write_amp    ≈ snapshot_len / checkpoint_bytes
```

按 16 MiB chunk 估算：

| 文件大小 | chunk 数 | meta 大小 | 默认 16 MiB checkpoint 的 meta/数据比 | 128 MiB checkpoint 的 meta/数据比 |
|---|---:|---:|---:|---:|
| 10 GiB | 640 | 约 20 KiB | 0.12% | 0.015% |
| 1 TiB | 65,536 | 约 2.0 MiB | 12.5% | 1.6% |
| 4 TiB | 262,144 | 约 8.0 MiB | 50% | 6.25% |
| 7.5 TiB | 481,933 | 约 15.5 MB（14.8 MiB） | 约 92% | 约 12% |

因此这不是 NFS 专用问题：

- **大文件 + 默认 checkpoint**：每收 16 MiB 就重写数 MB 甚至十几 MB meta，
  还要计算全量 BLAKE3、分配完整缓冲区、做 `rename` 和父目录 `fsync`；本地
  NVMe、tmpfs 和 50GE 高吞吐大文件同样会被 CPU、内存拷贝和持久化系统调用
  放大，文件越大小越明显。
- **NFS/网络存储**：每次提交额外产生整份 meta 的 NFS 写回与一次
  `fsync/rename/dir fsync`，加剧写回突发并延长 `ACK_COMMIT` 等待；数据
  `.part` 的 `fdatasync` 仍存在，meta 搬走也不能消除数据写回本身。
- **50GE 等高带宽场景**：提交频率随吞吐增加；当前实现每提交还需克隆/编码
  完整 meta，即使 meta 较小也会产生与文件大小无关的固定内存拷贝和系统
  调用开销。现有 32 GiB 50GE 测试的 meta 仅约 64 KiB，掩盖了随文件规模
  增长的部分；更大文件（4 TiB、7.5 TiB）会暴露出来。

### 1.3 现场观察（动机，不是实现分支）

2027-01-01/02 观察 h12（`/raid0` 为 NFSv3）上的 `qsync receive`：

- 主线程约每 1.1–1.3 s 进入 `folio_wait_bit_common`/`wait_on_commit`，
  对应 `fdatasync(.part)` 与 NFS 写回突发；
- 期间 NFS `WRITE` 平均速率高于有效接收数据速率约 10–15%，与每次提交
  重写约 15.5 MiB `.meta` 的量级相符；
- NFS 写回突发时可能出现接收端提交等待较长、发送端 inflight 窗口耗尽，
  经 SSH 反向隧道反压使 recv 下降。

该观察只用于说明通用 meta 写放大和提交语义问题，设计不包含 NFS/SSH
特殊路径。

## 2. 设计原则

1. **不改持久性语义**：`fdatasync(.part)` → meta（本次提交）持久化 →
   `ACK_COMMIT` 的顺序和崩溃恢复保证不变。
2. **meta 与目标同目录同文件系统**：保持现有 `.qsync.meta` 路径和残留
   清理规则，不引入跨节点/跨容器不可见的本机临时文件。
3. **通用收益**：单次提交的 meta 写入与总 chunk 数解耦，只与本次提交的
   chunk 数相关；压缩成本按数据量摊销；不依赖文件系统类型或链路速率。
4. **默认行为不变**：默认 chunk 16 MiB、checkpoint 16 MiB/100 ms、并行度、
   inflight 和协议均不变；不要求用户为省 meta 调大 chunk。
5. **兼容性明确**：新版本可读旧 v1 meta 并迁移；旧版本遇到新格式必须
   明确报错，不能静默用旧快照续传。

## 3. meta v2 格式：快照 + 增量日志

采用**单文件 v2 `.meta`**，而不是独立 sidecar 日志：

- 路径仍为 `<dest>.qsync.meta`，`.qsync.meta.tmp` 仅用于初始化和压缩时
  原子替换；`.part`/`.meta` 清理、符号链接拒绝和 `--overwrite` 语义不变。
- 不采用 `.meta.log` 独立 sidecar，因为旧版本 qsync 可能只读取旧快照并
  忽略日志，静默以过期 bitmap 续传；单文件内版本号变更可让旧版本明确
  拒绝。
- 所有整数保持大端（与现有 meta 一致）。

### 3.1 v2 快照布局

v2 快照的前缀与 v1 完全相同，只是 `version = 2`，校验只覆盖快照部分：

```text
offset  size          field
0       8             magic = "QSYNMETA"
8       4             version = 2
12      16            transfer_id
28      8             file_size
36      4             chunk_size
40      8             chunk_count
48      8             source_size
56      8             source_mtime_ns (i64)
64      8             source_ino
72      8             source_dev
80      4             bitmap_len = ceil(chunk_count / 8)
84      4             hashes_len = chunk_count × 32
88      bitmap_len    completed_bitmap
...     hashes_len    chunk_hashes（未提交 chunk 的 32 B 全 0）
snapshot_len-32 32    snapshot_checksum = BLAKE3-256(快照前缀全部字节)
```

`snapshot_len = 88 + bitmap_len + hashes_len + 32`。v2 文件在
`snapshot_len` 之后到 EOF 是 0 条或多条日志记录；空日志表示快照即最新
状态。v1 文件总长仍必须严格等于 `snapshot_len` 且 `version = 1`。

### 3.2 日志记录格式

每条记录对应一次提交中新增的 committed chunk 集合：

```text
offset  size      field
0       4         magic = "QSNJ"
4       2         journal_version = 1
6       2         flags = 0
8       4         record_len = 64 + 40 × chunk_count
12      8         seq（从 1 开始，每次提交严格 +1）
20      4         chunk_count（>= 1）
24      8         reserved = 0
32      40 × N    条目：chunk_id (u64) + hash (32 B)，按本次 pending 顺序
64+40N-32 32      record_checksum = BLAKE3-256(本记录前 record_len-32 字节)
```

记录总长 `record_len = 64 + 40 × chunk_count`。加载时校验：

- `magic`、`journal_version`、保留字段必须合法；
- `record_len` 必须精确等于公式，且无整数溢出；`chunk_count <= chunk_count`
  （meta 中的总 chunk 数）；
- 每个 `chunk_id < chunk_count`，不允许未提交 hash 使用非零值等
  `TransferMeta::validate()` 约束；
- `seq` 必须等于上一条有效记录 `seq + 1`（快照后从 1 开始）；
- 同一条记录不允许重复 `chunk_id`；
- 对已 committed 的 `chunk_id`，若 hash 相同则视为幂等（允许重复回放），
  若 hash 不同则报 meta 损坏；
- 校验和失败、长度不一致、序号不连续均为 meta 损坏。

记录只写 pending chunk 的 `chunk_id + hash`；bitmap 由回放时置位恢复，避免
为大文件重复写整份 bitmap 和 hash 区。每条记录相对全量快照只增加
`O(本次提交 chunk 数)` 字节；常规 checkpoint 一个批次通常只有个位数到
数百个 chunk，记录通常为几百 B 到几十 KiB。

### 3.3 尾部截断与恢复规则

append-only 日志在崩溃瞬间可能留下未写完的尾部记录。加载规则：

1. 读取并校验 v2 快照（`magic/version/长度字段/snapshot_checksum`），
   构造基础 `TransferMeta`。
2. 从 `snapshot_len` 起按顺序解析日志记录并回放；遇到无效记录时：
   - 若损坏点之后不存在任何可解析的、校验有效的后续记录（尾部未完成
     记录/全零或截断尾部），则把该位置视为有效日志结尾，丢弃其后所有
     字节，并把 `.meta` 截断到有效结尾；
   - 若损坏点之后仍存在有效后续记录，或序号/内容冲突表明中间记录损坏，
     按 meta 损坏处理（退出码 9；`--overwrite` 才清理重启）。
3. 截断使用 `set_len(valid_end)` 并 `sync_all` 成功后才允许继续追加；
   截断失败直接报错，不带着脏尾部追加。
4. 回放完成后执行完整 `TransferMeta::validate()`；失败按现有规则处理。
5. 加载后保留 `journal_len = valid_end - snapshot_len` 和 `next_seq`，
   新记录从 `valid_end` 追加。

说明：只丢失文件末尾未完成的一条日志记录等价于丢失最近一次尚未完成
持久化的 checkpoint；对应数据 chunk 会按续传语义重新传输，不会导致数据
错误。中间损坏仍必须显式报错，不静默丢弃后续已持久化进度。

### 3.4 版本兼容与迁移

- 新解码器支持读取 `version = 1`（严格总长、整体校验）和 `version = 2`
  （快照 + 日志回放）。
- 新版本创建新传输时直接写 v2 空日志快照。
- 新版本续传仍在进行中的 v1 传输时，在 `prepare()` 通过现有原子替换流程
  （`.meta.tmp` → `sync_all` → `rename` → 父目录 `fsync`）把 v1 快照迁移
  为 v2 空日志快照，保留原 `transfer_id`、bitmap、hash 和源身份；迁移完成
  前旧 v1 文件和 `.part` 仍保持一致。已完成可直接 `finish` 的 v1 分支按
  现有完成路径删除 meta，无需迁移。
- 旧版本 qsync 遇到 v2 的 `version != 1` 返回“不支持的 meta version”
  （退出码 9），不会用旧快照静默续传；降级续传必须显式 `--overwrite`
  重新开始，或继续使用能读取 v2 的版本。该兼容策略在实现时同步
  `docs/v0.1-implementation-spec.md`、`docs/user-guide.md` 和发布说明。

## 4. 写入、提交与压缩流程

### 4.1 接收端持有状态

`Receiver` 的 commit coordinator（主线程，单写者）额外持有：

- `.meta` 的读写文件句柄（或每次追加时打开，优先持久句柄以减少 NFS 操作，
  实现时验证跨 rename 后需重新打开）；
- `journal_len`、`next_seq`、最近校验/快照长度；
- 压缩阈值 `compact_threshold = max(1 MiB, snapshot_len / 2)`。

worker 只通过现有 `commit` 互斥量登记 pending chunk，不直接读写 meta；
meta 追加/压缩仍在 coordinator 中串行执行，不新增锁顺序反转或多写者。
`maybe_commit()` 每次提交不再克隆/编码完整 `TransferMeta`：从 pending 构造
只含增量条目的记录缓冲区；持久化成功后，在 commit 锁内逐条调用
`set_chunk_committed()` 更新内存 meta、清空 pending 并更新 `last_commit`。
压缩时才会重建完整快照（此时允许一次性克隆/编码完整 meta）。

### 4.2 新建传输

1. `TransferMeta::new()` 生成空 bitmap/全 0 hash 的 v2 快照。
2. 在目标同目录写 `.meta.tmp`，`sync_all`，原子 `rename` 为 `.meta`，
   `fsync` 父目录（复用现有 `write_meta_atomic()` 语义，只改变编码版本为
   2、空日志）。
3. 打开 `.meta` 作为 journal 句柄，`journal_len = 0`、`next_seq = 1`。

### 4.3 每次 checkpoint 提交

对 `pending` 非空且满足提交条件时：

1. 保持现有顺序：先对 `.part` 调用 `fdatasync`（`File::sync_data()`）。
2. 计算 `record_len = 64 + 40 × pending.len()`。
3. 如果 `journal_len + record_len > compact_threshold`，走压缩路径（见
   4.4），否则：
   - 在内存中编码一条 `seq = next_seq` 的日志记录（含 BLAKE3 校验）；
   - 从当前有效结尾追加写入 `.meta`（`write_all` 完整记录），调用
     `sync_all` 确保记录和文件长度持久化（与现有 meta 持久化强度一致）；
   - 成功后更新 `journal_len += record_len`、`next_seq += 1`。
4. 在 commit 锁内应用 pending 到内存 `TransferMeta`、更新
   `last_commit`、清空 pending。
5. 发送该批 pending 的 `ACK_COMMIT`（沿用现有 `send_committed_acks`）。

任何一步失败：不更新内存 meta、不发送对应 `ACK_COMMIT`；接收端走现有
错误中止路径，`.part` 可能保留已写入数据，下次按上次持久化 meta 续传并
重传未提交 chunk。追加写入使用单次完整记录写入；若中途失败留下短记录或
垃圾尾部，由 §3.3 下次恢复截断，不在内存中继续追加。

### 4.4 压缩（全量快照）

触发条件：`journal_len + record_len > max(1 MiB, snapshot_len / 2)` 时，
不追加日志，直接把当前已提交状态加上本次 pending 写成新的 v2 快照：

1. 在内存构造包含 pending 的 `new_meta`（允许这次一次性克隆完整 meta）。
2. 编码 v2 快照（空日志），写入 `.meta.tmp`，`sync_all`。
3. `rename(.meta.tmp, .meta)`，`fsync` 父目录。
4. 更新内存 meta、`journal_len = 0`、`next_seq = 1`，重新打开/定位
   `.meta` 追加句柄。
5. 发送 pending 的 `ACK_COMMIT`。

压缩阈值把日志大小限制在 `max(1 MiB, snapshot_len / 2)`：大文件恢复读取
总量不超过约 1.5 倍快照；小文件下限 1 MiB，避免过于频繁压缩。按每次
提交记录几十到几百字节计，压缩一次可摊销数千到数万次提交。压缩期间若
崩溃：

- rename 前：旧快照 + 旧日志完整可恢复；本次 pending 未持久化，ACK 未
  发送，重传即可；
- rename 后、父目录 fsync 前：崩溃后可能看到旧文件（旧快照+旧日志）或新
  快照，两者都自洽；由于 ACK 尚未发送，重传本次 pending 安全；
- 父目录 fsync 完成后才发送 ACK。

### 4.5 最终提交

`finish()` 沿用现有流程：确认 bitmap 全 1、强制提交全部 pending（走
4.3/4.4 使最后一批持久化）、最终 `fdatasync(.part)`、`rename`、目录
`fsync`、删除 `.meta`、再次目录 `fsync`。删除 meta 前按需关闭 journal
句柄；`.meta.tmp` 残留按现有残留逻辑清理。若 rename 后、删 meta 前崩溃，
下次按“已提交完成”分支处理（与 v1 相同，v2 快照/日志已完整）。

## 5. 崩溃恢复矩阵

| 崩溃时点 | 磁盘状态 | 重启后的行为 | 是否安全 |
|---|---|---|---|
| `.part` 数据写入后、`fdatasync` 前/中 | 数据可能未持久；meta 未变 | 从上次持久化 meta 续传，重写未提交 chunk | 是 |
| `.part` `fdatasync` 后、日志追加前 | 数据持久；meta 未记录本批 | 按旧 meta 续传，本批重写（幂等） | 是 |
| 日志记录部分写入/未 `fsync` | 尾部可能短记录/零/垃圾 | 校验尾部规则截断到最后有效记录，重传未提交 chunk | 是 |
| 日志记录 `fsync` 后、`ACK_COMMIT` 前 | 记录已持久；ACK 未发 | 续传时回放该记录，已提交 chunk 跳过 | 是 |
| 压缩写 `.meta.tmp` 中/rename 前 | 旧 `.meta` 完整；`.meta.tmp` 残留 | 继续使用旧文件（快照+日志）；`--overwrite` 或后续压缩清理 tmp | 是 |
| 压缩 rename 后、目录 fsync/ACK 前 | 可能旧快照+旧日志或新快照 | 任一状态自洽；本批未 ACK，必要时重传 | 是 |
| 最终 rename 后、删 meta 前 | 目标完整 + meta 残留 | 现有“已提交完成”分支清理 meta 成功 | 是 |
| snapshot 校验失败/中间日志损坏 | 文件损坏 | 退出码 9；`--overwrite` 清理后重来 | 按既有语义 |

## 6. 配套改动：`idle_workers` 过早提交

这是独立于 meta 格式的通用提交语义修正，建议作为第二阶段或独立提交
实施，可与 meta v2 分开评审/回归：

- 问题：`ReceiverState::maybe_commit()` 当前在 `active_chunks == 0` 时立即
  触发提交，即使 `pending_bytes < checkpoint_bytes` 且未到 interval。多
  worker 在 chunk 完成边界可能同时短暂没有 active chunk（尤其单条 SSH
  隧道限速下），导致实际提交间隔远小于用户配置（h12 观察约 128 MiB 而非
  4 GiB），且提前触发额外的 `.part` `fdatasync` 和 meta 写入。
- 设计：
  - 保持 `force`、`all_done`、`pending_bytes >= checkpoint_bytes`、
    `last_commit.elapsed() >= checkpoint_interval` 条件不变；
  - 为 `active_chunks == 0` 增加**连续空闲宽限期**：记录首次观察到空载的
    时间 `idle_since`；只有 `idle_since` 持续超过短阈值（初始建议 5 ms，
    实现阶段通过 50GE/本地/NFS 测试确认，不新增 CLI 参数）且 pending 非空
    时才按 idle 提交；期间任何新 chunk 开始（`mark_chunk_active`）立即
    重置 `idle_since`。
  - 主循环在等待条件变量时按剩余宽限期定时唤醒；真正等待 ACK 的发送端
    仍会在宽限期结束后得到提交，不会死锁；`--idle-timeout` 超时逻辑不变。
  - 宽限期只影响 idle 触发分支，默认 16 MiB/100 ms 在字节/时间阈值先满足
    时无行为变化；50GE 默认和调大 checkpoint/inflight 的配置都要验证无
    吞吐回退。

## 7. 实现触点（计划）

- `crates/qsync-core/src/checkpoint/meta.rs`：
  - 保留 v1 编码/严格解码用于兼容测试；
  - 增加 v2 快照编码/解码（版本 2、快照前缀校验、总长不再等于快照长）；
  - 增加日志记录编解码、校验、回放/幂等应用、尾部扫描/截断规则；
  - 单测覆盖格式、损坏、序号、重复/冲突、尾部矩阵、压缩阈值判定。
- `crates/qsync-core/src/transfer/receiver.rs`：
  - `Receiver`/状态增加 meta journal 句柄、`journal_len`、`next_seq`、
    压缩阈值；`prepare()` 支持 v1 迁移、v2 加载/尾部截断、新建 v2；
  - `maybe_commit()` 改为增量记录追加/压缩，去掉常规提交中的完整 meta
    克隆与全量编码；失败不更新内存/不 ACK；
  - `finish()` 关闭句柄并复用现有清理；残留路径保持 `.part`/`.meta`/
    `.meta.tmp` 三项；
  - 配合 §6 的 idle 宽限期状态。
- 不变：控制协议 v3、`FileInfo`/`Config` 字段、56 B 帧格式、chunk 哈希
  算法、`.part` 布局、CLI 参数和默认值、sender/SSH/QUIC/SOCKS5/常驻
  server 路径。
- 文档（实现时同步）：`docs/v0.1-implementation-spec.md` §8.2/§8.3/§8.5/
  §11、`docs/user-guide.md`（meta version 升级与降级说明）、
  `docs/README.md`、`AGENTS.md`、发布说明。

## 8. 测试与验收

### 8.1 单元测试

- v1 快照编码/严格校验保持通过；v2 空日志快照、单条/多条日志记录往返。
- v2 快照 checksum、magic、version、bitmap_len/hashes_len/文件长度损坏；
  v1 读取 v2 必须报 unsupported version。
- 日志 magic/version/record_len/seq/chunk_count/保留字段/checksum/重复 chunk/
  越界 chunk/hash 冲突检测；幂等重复回放同一记录成功，hash 不同报错。
- 尾部截断：在每个字节边界截断最后一条记录都能恢复到上一条有效记录并
  截断干净；中间记录损坏且后续仍有有效记录必须报错；全零/垃圾尾部按规则
  处理。
- 压缩：超过阈值触发压缩、快照包含 pending、压缩后日志重置 seq=1；
  压缩前/后状态一致；v1→v2 迁移保留 bitmap/hash/transfer_id/source。
- 性能/写量单测：构造大量 chunk（如 1 TiB/4 TiB 几何）后连续提交小批次，
  验证每次提交写入字节为 `64 + 40N` 量级而非完整 snapshot；达到阈值后
  压缩一次且后续继续增量。

### 8.2 集成与故障测试

- 现有 `cargo test --workspace` 全部通过；更新依赖 `.meta` 的测试夹具，
  保留旧 v1 meta 续传/迁移用例。
- e2e：新建传输后检查 `.meta` 为 v2 且每批提交只增长增量；`kill -9` 在
  10%/50%/90% 及小 checkpoint 高频提交下重跑，SHA 一致、已完成 chunk
  不重传（除 checkpoint 窗口）；重复 chunk 幂等 ACK。
- 崩溃残局：日志尾部截断/校验失败恢复、压缩前/rename 后/删 meta 前残局、
  `.meta.tmp` 残留、`.part` 尺寸错误、符号链接拒绝、`--overwrite` 清理
  v2 与 v1 残留、已完成分支清理。
- 跨传输续传：TCP↔QUIC 续传（v2 meta）、`qsync receive` 与常驻 server
  路径继承的 receiver 测试；元数据 version 迁移后的第二次续传。
- 与 `--write-mode buffered|direct`、`--blake3`（如有）、`receive`、
  `--bw-limit` 等现有选项组合无回归。

### 8.3 性能与通用性验收

- **meta 写量**：对 4 TiB/16 MiB chunk（262,144 chunks、快照约 8 MiB）
  的单元/微基准，提交 1/8/128 个 chunk 时实际追加字节分别为约 104 B/
  384 B/5.1 KiB，而不是 8 MiB；常规提交不再执行完整 meta 克隆、全量
  BLAKE3 和 `rename/dir fsync`。
- **恢复开销**：日志不超过 `max(1 MiB, snapshot_len/2)`；大文件恢复读取
  总量不超过约 1.5 × snapshot_len（小文件另加 1 MiB 下限）；压缩摊销
  可忽略。
- **50GE/LAN 回归**：在 50GE 环境用 tmpfs/现有 32 GiB 或更大文件，至少
  对比 TCP P8/P16、QUIC N8、`--write-mode direct`（NVMe 环境）、大文件
  几何微基准；吞吐、CPU、RSS 相对当前不退化（目标噪声范围内，特别检查
  默认 16 MiB/100 ms 与调大 checkpoint/inflight 两种配置）。不改变默认
  参数。
- **NFS/慢存储烟测**：NFS 上连续提交/压缩/续传通过；记录 meta 写入不再
  产生整份 meta 的周期写回突发（数据 `.part` 写回仍由存储/文件系统决定，
  不在本设计虚报消除）。
- **语义验收**：控制协议仍为 v3、帧格式和 `.part` 不变；`fdatasync(.part)`
  → meta 持久化 → ACK 顺序在测试/代码审查中可验证；任意崩溃点重跑最终
  SHA/BLAKE3 一致；旧 v1 可迁移、旧二进制拒绝 v2 不会静默续传。

## 9. 已评估但不采用的方向

- **meta 写到 `/dev/shm/{user}/{数据目录}` 或本机临时目录**：破坏主机重启/
  掉电后的 meta 持久性，跨节点/容器/共享 NFS 续传不可见，存在路径冲突和
  清理问题；`kill -9` 能通过但真实崩溃/重建容器会丢失全部进度。即使只把
  meta 移走，`.part` 的 `fdatasync` 和 NFS 数据写回仍存在；若最终仍要写回
  目标存储，则写入量没有减少。不作为默认或隐藏选项。
- **独立 `.meta.log` sidecar**：旧版本可能忽略日志而用旧快照续传；单文件
  v2 版本号可强制旧版本拒绝，且不增加残留文件种类。
- **调大 chunk 规避 meta 大小**：会放大失败重传/续传窗口，且默认改变会
  影响小文件和高丢包场景；本设计通过增量日志解决，保持默认 16 MiB chunk。
- **按 NFS/50GE 分支或自动调参**：违反通用工具边界；不检测文件系统类型、
  不按吞吐动态改 checkpoint/chunk/inflight。
- **绕过 `fdatasync` 或先 ACK 后同步 meta**：违反协议持久性不变量，明确
  禁止。

## 10. 复查记录（2027-01-02）

- **复查结论**：设计按“通用、对 50GE 等所有场景有效”重新收敛；采用单文件
  v2 快照 + append-only 增量日志 + 周期压缩；拒绝将 meta 放到 `/dev/shm`；
  `idle_workers` 宽限期作为可独立实施的配套语义修正。
- **复查修正点**：
  - 原“把 meta 移到本地 tmpfs”思路改为保留目标目录内的增量持久化，避免
    持久性/多节点/容器问题，并确保旧版本不会静默使用过期快照。
  - 明确单次提交不再克隆/编码完整 `TransferMeta`，增量记录编解码与内存
    更新分离，持久化成功后才更新并 ACK。
  - 明确日志尾部截断、中间损坏、压缩 rename 前后各崩溃窗口的恢复规则
    和测试矩阵。
  - 明确压缩阈值与恢复开销上界，以及 v1→v2 迁移/旧版本拒绝策略。
  - `idle_workers` 修正不采用固定长延迟一刀切影响 50GE；使用短连续空闲
    宽限期并单独验收默认/大 checkpoint 配置。
- **实现状态**：见 §11；设计阶段的代码、spec、用户指南和 AGENTS 同步已完成。

## 11. 实现记录（2027-01-02）

### 11.1 代码

- `crates/qsync-core/src/checkpoint/meta.rs`：保留 v1 编码/严格解码
  （`encode_v1`/`decode_v1`）；`encode()` 输出 v2 空日志快照；新增
  `DecodedMetaFile`、`JournalEntry`、`encode_journal_record`、
  `journal_record_len`、日志解析/回放/尾部扫描与截断位置计算。加载时校验
  快照 checksum/长度，日志记录校验和/版本/保留字段/长度/`seq`/重复/越界/
  hash 冲突；尾部未完成或校验失败且其后无有效记录时丢弃，中间损坏或有后续
  有效记录、以及 checksum 有效但违反语义约束时报错（退出码 9）。
- `crates/qsync-core/src/transfer/receiver.rs`：新增 `MetaJournal` 串行管理
  `.meta` 句柄、`snapshot_len`/`journal_len`/`next_seq`/`compact_threshold`；
  `prepare()` 支持 v2 加载、尾部截断（`set_len` + `sync_all`）、进行中 v1
  meta 原子迁移、全新 v2 创建；`maybe_commit()` 先 `fdatasync(.part)`，常规
  路径只追加增量记录并 `sync_all`，达到 `max(1 MiB, snapshot_len/2)` 时
  关闭旧句柄并原子写新快照后重开；持久化成功后才更新内存 meta 并 ACK；
  `finish()` 删除 meta 前关闭句柄；`stats()` 不再克隆完整 `TransferMeta`。
- `idle_workers` 增加 5 ms 连续空闲宽限期（`IDLE_COMMIT_GRACE`），新 chunk
  `mark_chunk_active()` 立即重置 `idle_since`，主循环按剩余宽限期设置
  condvar 等待超时；`force`/`all_done`/`checkpoint_bytes`/`checkpoint_interval`
  条件不变。
- 未修改控制协议 v3、56 B 帧、chunk 哈希、`.part` 布局、CLI 参数/默认值、
  sender/SSH/QUIC/SOCKS5/常驻 server 路径；`.part`/`.meta`/`.meta.tmp`
  路径和清理语义不变。

### 11.2 测试

- `meta.rs` 单测：v1/v2 往返、v1 严格解码拒绝 v2、日志回放、幂等重复与
  hash 冲突、重复/越界/`seq` 错误、版本/flags/reserved/chunk_count/长度/
  checksum/magic 损坏、尾部逐字节截断恢复、全零/垃圾尾部、中间损坏且有
  后续有效记录报错、末尾损坏截断、压缩记录写量 104 B/384 B/5.1 KiB、
  4 TiB/16 MiB chunk 快照 8,421,496 B 几何。
- `receiver.rs` 单测：新传输 v2 创建与逐次追加、超过阈值压缩并重置
  `seq`、v1 进行中迁移保留进度、v1 已完成不迁移直接 finish、尾部截断后
  继续追加、中间损坏拒绝及 `--overwrite` 清理重建、空闲宽限期延迟提交
  与活跃 chunk 重置。
- e2e：新增真实二进制常驻 server 首次 journal checkpoint 后 kill -9、重启
  续传并校验 SHA 清理 v2 meta；既有 51 项 e2e 与 loopback 15 项全部通过。
- 验证命令：`cargo fmt --all -- --check`、`cargo clippy --workspace
  --all-targets -- -D warnings`、`cargo test --workspace` 通过（共 260 项）。
- 未执行：50GE/LAN 大文件几何吞吐与 CPU/RSS 回归、NFS 实机烟测（需目标
  测试环境）；当前运行中的 h12 传输未做重启或干扰。后续在 50GE/NFS 环境
  按 §8.3 补测并记录。
- 发布说明：当前仓库没有未发布版本的 release notes 文件；下一版本发布时
  补充 meta v2 升级/降级说明（旧版本拒绝 v2，降级续传需 `--overwrite`）。
