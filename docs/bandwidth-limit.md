# 带宽限制设计（`--bw-limit`）

- **状态**：实现完成（2027-01-01）；`qsync-core` 共享节拍器、CLI
  `--bw-limit`、`receive` 转发、低速告警及 7 项 e2e 已落地；
  `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D
  warnings`、`cargo test --workspace`（245 项）通过；复查已通过（2027-01-01，
  未发现功能性或阻塞问题）。未修改控制协议、帧格式或 `.meta`。
- **目标**：为 qsync 发送端增加可选的总带宽上限，覆盖 TCP/QUIC 数据面
  和所有数据路径（直连、SSH 隧道、SOCKS5、`auto`、常驻 server、
  `qsync receive`），不改变控制协议 v3、56 B 帧格式、checkpoint 和续传
  语义。
- **非目标**：接收端/服务端强制入站限速、每连接独立限速、SSH 控制通道
  或独立 `ssh -N -L` 进程限速、拆帧平滑或零突发整形、随时间变化的限速
  计划、替代 `tc`/防火墙/链路 QoS、运行时动态改速。

## 1. CLI 与参数解析

```text
qsync send ... --bw-limit SIZE
qsync receive ... --bw-limit SIZE
qsync sender --stdio ... --bw-limit SIZE   # 内部命令，由 receive 转发
```

| 参数 | 行为 |
|---|---|
| `--bw-limit SIZE` | 发送端聚合数据速率上限，单位为字节/秒；不设置表示不限速（默认） |

- `SIZE` 复用现有 `parse_size` 语法（大小写不敏感）：支持 `k`/`m`/`g`/`t`
  及 `KiB`/`MiB`/`GiB`/`TiB` 等后缀，`k`=1024、`m`=1024²、`g`=1024³；
  例如 `100m` = 100 MiB/s，`500k` = 500 KiB/s；也接受裸字节数。
- 值必须大于 0；`0`、负数或非法格式返回参数/用法错误（退出码 2）。
- `qsync send` 和 `qsync receive` 均接受 `--bw-limit`；隐藏命令
  `qsync sender --stdio` 接受同参数，由 `qsync receive` 转发。
- `qsync server` 不接受 `--bw-limit`。`send --server-socket` 的限速属于
  发送端本机会话参数，在本地 sender 生效，不作为“非默认 server 侧参数”
  报错。
- 未设置时不创建限速器，不加锁、不睡眠，不影响现有默认路径和吞吐。

## 2. 实现位置与范围

所有发送路径最终都进入 `qsync-core` 的 `send_streams()`，由每条数据流
的 worker 线程调用 `send_chunk()`，按 1 MiB 帧写入 CHUNK_DATA：

- `SenderOptions` 增加可选限速值（`Option<u64>`，字节/秒）；`validate_options`
  拒绝 `Some(0)`（返回 `Config` 错误，或直接使用非零类型），不能只依赖 CLI
  的 `parse_positive_size`，避免库调用路径除零。
- `send_streams()` 在设置了限速时创建一个共享的限速器（`Arc`），所有
  worker / QUIC stream / QUIC 连接共用同一个实例。
- `send_chunk()` 在每帧 `writer.send_frame(...)` 之前按该帧 payload 字节
  数申请发送时间；限速器计算出的等待时间用完后才写帧。
- 不修改 `DataStream`/`StreamWrite`、QUIC 传输实现、接收端、控制协议、
  帧格式、`.meta` 和 checkpoint 路径。

覆盖范围：

| 场景 | 是否生效 | 说明 |
|---|---|---|
| `send` TCP 直连 / `auto` | 是 | 走统一 `send_streams()` |
| `send` QUIC（单/多连接、多 stream） | 是 | 所有连接和 stream 共用同一个总速率上限 |
| `send --data-path ssh` / `auto` 回退 | 是 | 限速作用于 qsync TCP 帧，先于 SSH 隧道写入；不限速 SSH 进程本身 |
| `send --data-path socks5` | 是 | 帧写入前限速，代理转发不感知限速 |
| `send --server-socket` | 是 | sender 在客户端，限速在本地生效；server 无新参数 |
| `receive`（SSH pull） | 是 | `receive` 把 `--bw-limit` 转发给远端隐藏 `sender --stdio`；源端 qsync 需支持该参数 |
| `server` / 接收端 | 否 | 不提供接收端强制入站限速；`server` 不接受该参数 |
| SSH 控制通道 | 否 | 仅 JSON Lines 控制消息，流量很小，不限速 |

## 3. 限速算法

### 3.1 共享节拍器

采用发送端共享的节拍调度（等价于无突发令牌桶）：

- 状态为一个互斥保护的虚拟发送时间 `next_send: Instant`，初始为创建时刻。
- 每帧写前调用 `acquire(size)`：在锁内取 `base = max(next_send, now)`，
  令 `next_send = base + size / rate`，返回 `wait = next_send - now`；
  释放锁后在锁外等待 `wait`，再写帧。
- 所有 worker 共享同一 `next_send`，因此预定的发送时间严格按总字节数
  递增，聚合速率不超过 `rate`；空闲期间不累积令牌，空闲后不会出现补偿性
  突发。
- 首帧也按 `size / rate` 等待，不立即突发整帧；对短传输同样生效。
- 等待在锁外进行，不阻塞其他 worker 预约后续时隙。等待使用
  `Condvar` 可唤醒定时等待（或等价的可中断等待），限速器维护 cancel 标志；
  发送主线程在首个 worker 出错、关闭数据流时同时标记 cancel 并广播唤醒所有
  等待者，等待者立即返回取消/错误且不再写帧。避免低速率下等待完整预约
  时隙延迟出错退出和资源清理（每 worker 一次只预约为 1 帧，最坏等待约
  `parallel × 1 MiB / rate`）。
- 未设置 `--bw-limit` 时不创建该结构，热路径只保留一个 `Option` 分支。

计算使用整数时间基准（`Instant` 加纳秒/`u128` 字节速率换算），避免低速率
下逐帧取整误差累积导致速率偏快。

### 3.2 计费字节与帧粒度

- 计费对象是 CHUNK_DATA 的 payload 字节数（`length`），不含 56 B 帧头、
  AUTH/ACK/ERROR 等控制帧，也不含 TCP/IP、QUIC/UDP、SSH、SOCKS5 封装和
  重传开销。
- 协议 §6.4 规定 CHUNK_DATA 帧为 1 MiB（尾帧除外），本功能不改变帧
  划分和协议。因此限速以整帧为粒度：每 `1 MiB / rate` 发送一个 1 MiB 帧，
  瞬时突发最大 1 帧（1 MiB），长时间平均 payload 速率收敛到 `rate`。
  - `100m`：约每 10 ms 一帧；
  - `500k`：约每 2 s 一帧；
  - 小于 1 帧的文件按 `帧长 / rate` 延迟后发送。
- 低速时 `--idle-timeout`：接收端只在收到完整有效帧后刷新活动时间
  （`receiver.rs` 的 `state.touch()`）；同时 `--idle-timeout` 也传入 quinn
  的 `max_idle_timeout`（`quic.rs` 的 `transport_config`），QUIC 发送端和
  接收端连接都有相同的无流量超时。若 `1 MiB / rate` 不小于 idle timeout，
  接收端会因无有效帧而报超时（退出码 4），QUIC 也可能先触发连接空闲超时。
  默认 `--idle-timeout 60s` 对应的实际下限为 `1 MiB / 60 s ≈ 17.1 KiB/s`；
  接近或低于该速率时必须同时调大 `--idle-timeout`（`send`/`receive` 均有
  该参数，并留调度余量）。
- `send --server-socket` 不能通过 `send` 传入非默认 `--idle-timeout`
  （常驻 server 启动时固定）；若常驻 server 使用默认 60 s 且限速接近或低于
  上述下限，需在 `qsync server --control-socket`/`--start` 启动时指定更大的
  `--idle-timeout`。
- 统计起点：`started` 计时要包含限速等待（在首帧 `acquire` 之前初始化，
  或在 `send_streams()` 开始发送时初始化），使 `SenderStats.elapsed` 和最终
  吞吐摘要覆盖实际限速耗时；否则短文件或单帧文件会把首帧等待排除在外，报告
  失真。
- 不在 CLI 中按 idle timeout 硬拒绝（`--server-socket` 无法得知服务端固定
  的 idle timeout）；本端已知 idle timeout 且小于一帧发送间隔时，启动时在
  stderr 输出告警。

### 3.3 多 worker 与错误

- 所有 worker 共享同一节拍器，一个 worker 等待时其他 worker 仍可预约后续
  时隙；各连接之间不保证公平分配，只保证聚合上限。
- worker 在等待限速期间已持有当前 chunk 的发送责任，但接收端 ACK 只依赖
  已发送帧，不会形成死锁。
- 某 worker 预约时隙后失败会浪费至多一帧的时隙，不影响总速率上界。
- 限速器状态不持久化；每次启动重新从零开始，续传跳过的 chunk 不再发送、
  不消耗限速额度。

## 4. 语义边界

- 限制的是发送端应用层数据速率，不是物理线速上限。在线速/丢包/加密路径
  上，实际链路占用会高于 `--bw-limit`：帧头约 0.005%，另有 TCP/IP 头、
  QUIC/UDP 与 AEAD、SSH 加密与转发、SOCKS5 封装、重传等；需要严格不超
  物理链路容量时应留出余量（隧道和丢包场景尤其如此）。
- TCP 内核发送缓冲和 SSH/SOCKS5 转发缓冲可能吸收短暂突发，短时间窗口内
  观测速率可能高于限速值；长时间平均速率收敛到 `rate`。
- 只约束发送端写出数据；接收端写入磁盘的瞬时速率、控制消息和握手探测
  不受限。`send` 的远程 server、`receive` 的本地接收端都没有限速参数，
  也不对发送端做反向强制限速。
- 进度输出的速率、ETA 按进度线程周期采样，低速整帧发送时会有抖动；长期
  平均会反映限速后的实际速率。checkpoint 的时间阈值仍按原逻辑触发，
  `--checkpoint-bytes` 仍按累计字节触发，不受限速器直接影响。
- 续传行为不变：已提交 chunk 跳过；限速只作用于实际发送的 chunk。
  `--bw-limit` 不写入 `.meta`，不参与源身份/续传兼容性校验；重跑时可修改
  限速值而无需 `--overwrite`。

## 5. `qsync receive` 转发

- `ReceiveArgs` 增加 `--bw-limit`；`RemoteSenderOptions` 和
  `remote_sender_command()` 在非空时把 `--bw-limit <字节数>B` 传给远端
  `qsync sender --stdio`；`SenderStdioArgs` 同样增加该参数并传入
  `SenderOptions`。
- 限速在源端 sender 执行，经现有 `-R` 反向数据通道生效；本地接收端不
  额外限速 ACK 或写盘。
- 源端 qsync 需为支持 `--bw-limit` 的版本。旧版远端会在参数解析阶段报错，
  表现为 SSH 远端启动失败；`qsync receive` 本来就要求源端安装包含隐藏
  `sender --stdio` 的同版本 qsync，因此不新增兼容性分支。

## 6. 实现触点（计划）

- `crates/qsync-core/src/transfer/sender.rs`：`SenderOptions` 增加限速
  字段，`validate_options` 拒绝 `Some(0)`；共享限速器（含 cancel/Condvar
  唤醒）与单测（可拆为内部 `rate_limit` 模块，不新增依赖）；`started` 在
  首帧 `acquire` 之前初始化。
- `crates/qsync/src/cli.rs`：`SendArgs`/`ReceiveArgs`/`SenderStdioArgs`
  增加 `--bw-limit`（`--bw-limit` 为长参数名，字段 `bw_limit`），复用
  `parse_positive_size` 解析；参数非法返回退出码 2。
- `crates/qsync/src/client.rs`（`send`）与
  `crates/qsync/src/client/stdio.rs`（`run_sender_stdio`）：把限速值传入
  `SenderOptions`。
- `crates/qsync/src/receive.rs`、`crates/qsync/src/ssh.rs`：转发参数到
  远端 sender。
- 测试：`crates/qsync-core` 限速器单测，`crates/qsync/tests/e2e/` 限速
  e2e。
- 文档：`docs/v0.1-implementation-spec.md`、`docs/user-guide.md`、
  `docs/README.md`、`AGENTS.md` 同步。

## 7. 测试与验收

单元测试：

- 参数解析：`100m`、`500k`、`1g`、大小写和裸字节；拒绝 `0`、负数、
  空值、非法后缀。
- 限速器：单次申请等待时间、连续申请的时间间隔、多线程并发聚合上限、
  空闲后不产生突发、未设置时不等待、cancel 唤醒后等待者立即返回。
- `SenderOptions` 传入 `Some(0)` 返回配置错误；`started` 计时包含首帧等待。
- 续传跳过 chunk 不参与限速计费。

e2e 测试：

- TCP 直连和 QUIC：固定小文件（例如 8 MiB）配合较低限速（例如 `4m`），
  校验成功、SHA-256 一致、传输段耗时接近 `filesize / rate`（容差 ±20%）。
- `--data-path ssh`（fake SSH）和 SOCKS5（fake proxy）e2e 各覆盖一次
  限速传输，确认参数在所有路径均生效。
- `receive`（fake SSH）：确认远端命令包含 `--bw-limit`，传输成功且耗时
  受限；远端拒绝/缺少参数时按现有启动错误退出。
- `send --server-socket`：限速作为会话参数被接受并生效，不触发常驻
  server 侧参数冲突。
- 续传：kill -9 后重跑，跳过已提交 chunk、SHA 一致；并覆盖修改
  `--bw-limit` 后重跑（不要求 `--overwrite`）。
- 低速与 idle timeout：覆盖 `1 MiB / rate` 接近或超过 `--idle-timeout` 时
  的失败路径，以及调大 `--idle-timeout` 后的成功路径。
- 默认回归：不传 `--bw-limit` 时既有测试和吞吐路径不变。

验收标准：

- 测量区间为传输段：从发送端开始首帧限速等待（或首帧写出前）到最后一帧
  写出完成，不包含建连、SSH 握手和 `finish` 结果交互；对不少于 8 帧的
  传输，平均 payload 速率不超过 `rate × 1.2`，且不低于 `rate × 0.8`；
  1 帧以内的小文件传输段耗时不少于 `帧长 / rate` 的合理比例（如 ≥ 0.8
  倍）。
- 不设置 `--bw-limit` 时无新增协议行为、无热路径可观测退化。
- 控制协议仍为 v3，帧格式、`.meta` 布局、checkpoint 和续传语义不变。

## 8. 后续扩展点（不实现）

- 接收端/服务端强制入站限速（需要基于 ACK/窗口的流控或 server 侧配置）。
- 每连接独立限速、按优先级/权重分配。
- 小于 1 MiB 帧的平滑限速（需要协议允许变长帧或改造写入路径）。
- 限速计划/时间窗口、动态调整、跨进程配合 `tc`。
- SSH 控制通道、独立 `ssh -N -L` 进程或代理链路的限速。

## 9. 复查记录（2027-01-01）

- **复查结论**：未发现功能性或阻塞问题；实现与设计一致。
- **确认项**：限速在 `send_streams()` 公共路径创建，跨 worker/stream/QUIC
  连接共享；按 CHUNK_DATA payload 字节与 1 MiB 帧粒度计费；`started` 在
  首帧等待前初始化；`SenderOptions` 零速率在 `qsync-core` 校验阶段拒绝；
  首个 worker 出错后调用 `limiter.cancel()` 唤醒等待者；CLI、`receive`
  转发、`server` 拒绝、`--server-socket` 本地生效及低速告警均已接入；
  协议、帧格式和 `.meta` 未改。
- **验证**：`cargo fmt --all -- --check`、`cargo clippy --workspace
  --all-targets -- -D warnings`、`cargo test --workspace`（245 项，其中新增
  7 项 e2e）通过。
- **非阻塞说明**：
  - e2e 耗时断言和 `--idle-timeout 100ms` 失败场景依赖墙钟/调度，在高负载
    CI 上可能抖动；如遇偶发失败可放宽耗时上限或改用更确定性的失败判定。
  - 续传 e2e 使用预制 partial meta 后带 `--bw-limit` 重跑，未做“先以不同
    限速运行并 kill -9 后改限速重跑”的字面流程；现有 kill -9 续传测试已
    覆盖恢复机制，如需严格对应验收可补一条。
  - `cancel()` 由主线程轮询到首个错误后触发（约 10 ms 间隔），已通过
    `acquire` 的 worker 可能仍尝试写当前帧；`shutdown_streams()` 同时关闭
    连接，属于错误路径上的良性竞态。
