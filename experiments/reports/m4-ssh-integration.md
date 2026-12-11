# M4：SSH 控制协议与真实二进制

日期：2026-12-11  
状态：核心链路完成并通过 loopback 验证；真实 SSH、10 GiB 与完整故障矩阵留给
M5/M6。

## 目标

把 M3 原型里的 checkpoint、bitmap、幂等 ACK 和最终提交语义接入真实
`crates/qsync` 二进制：

- 一条 `qsync send <src> <user@host:path>` 命令完成传输。
- client 通过 SSH 启动远端 `qsync server --stdio`。
- 控制面使用 spec 第 5 节的 JSON Lines 消息。
- 数据面使用独立 TCP 连接、`AUTH`、56 B 帧和 `ACK_COMMIT`。
- resume bitmap 从 `config` 下发，不再依赖原型 `READY` 行。

## 实现位置

- `crates/qsync-core/src/protocol/control.rs`：控制消息、JSON Lines、字段校验、
  token/transfer id/bitmap 编解码。
- `crates/qsync-core/src/transfer/receiver.rs`：AUTH、帧校验、`write_at`、
  chunk 哈希、checkpoint、幂等重复 chunk、最终 rename。
- `crates/qsync-core/src/transfer/sender.rs`：调度器、发送、ACK 跟踪、源文件
  身份复检。
- `crates/qsync/src/{client,server,session,ssh}.rs`：SSH 进程、控制通道、远端命令、
  loopback 数据连接和退出码映射。server 用独立线程读控制 stdin；控制通道 EOF 会
  取消仍在等待的数据连接阶段，避免 client 中途退出后 server 无限 accept。收到
  `result` 后等待 SSH 退出最多 10 s，超时会 kill 子进程。
- 接收端和发送端都保留数据 socket 的副本；取消或任一 worker 失败时 `shutdown`
  其余连接，避免 `join` 卡在阻塞读写。接收端在 60 s 无有效帧时按 idle timeout
  中止并 shutdown 数据连接。
- client 每收到 1 s 定时器就打印累计发送字节；短传输不打印中间进度。
- `crates/qsync-core/src/error.rs`：wire/exit code 统一映射。

最终替换在 Linux 上使用 `renameat2(..., RENAME_NOREPLACE)`；`--overwrite` 时才
允许覆盖目标。这样补上了 M3 报告中“检查后 rename 存在竞态”的限制。

## 验证

### 构建与测试

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

全部通过。新增集成测试：

- `crates/qsync-core/tests/transfer_loopback.rs`：5 MiB + 1234 B，2 连接，
  4 MiB chunk，验证接收端重建目标、删除 `.part`/`.meta`。
- 同一测试文件：完整 bitmap + 已存在目标时，接收端不建立数据连接，直接清理
  meta；取消和 idle timeout 能关闭阻塞在 AUTH 读取的数据连接。
- `crates/qsync/tests/e2e.rs`：真实 `qsync` 二进制，本地 fake `ssh` 透传远端
  命令，2 连接传输并比较文件内容。

### 手工 loopback

环境：macOS 23.2.0 上的 Docker Desktop，Debian 13 容器；debug 构建用于 5 MiB /
512 MiB / 1 GiB 功能验证，release 镜像用于 64 MiB 烟测。手工结果未保存 raw
JSONL，未做 median/min/max，因此报告不把吞吐数字作为性能结论。

fake `ssh` 只把远端命令在本机执行，用来验证真实二进制的 SSH 调用参数、控制通道
和 TCP 数据面；它不验证真实 SSH 认证、网络路径或 NAT。

```bash
qsync send source.bin fake@localhost:/tmp/dest.bin \
  --ssh ./ssh --remote-bin /target/debug/qsync \
  --parallel 2 --chunk-size 4MiB
```

5 MiB 文件传输成功，目标内容一致，`.part`/`.meta` 均清理。

### 崩溃续传

512 MiB 随机文件，1 连接、4 MiB chunk；传输中 `kill -9` server：

- 崩溃时已提交 71/128 chunks（4 MiB chunk）。
- 重跑时请求 4 连接、16 MiB chunk；server 以 meta 中的 4 MiB 为权威 chunk size。
- client 跳过 71 chunks，只发送 239,075,328 B（57 chunks）。
- 最终 `cmp` 通过，`.part`/`.meta` 清理。

1 GiB 文件在相同 fake SSH 环境完成传输；该次运行只用于功能验证，不作为吞吐基线。

### 错误路径

| 场景 | 退出码 |
|---|---:|
| 目标已存在且未加 `--overwrite` | 5 |
| `--ssh` 指向不存在的文件 | 3 |
| `--chunk-size 3MiB` | 2 |
| 损坏 `.meta` | 9 |
| 源文件 mtime 变化导致身份不匹配 | 7 |

## 已知限制

- **并发模型与 spec §4 不同**：当前数据面每连接一个阻塞线程，控制面也是阻塞
  std I/O；没有引入 Tokio。v0.1 功能路径已验证，M5 再根据 profiling 决定是否
  改为异步任务。
- `--memory-limit` 只检查是否小于 `parallel * 1 MiB`；v0.1 每连接固定 1 MiB
  帧缓冲，不做运行时自适应缩容，完整动态预算属于过度设计。
- `--port-range` 已实现绑定和远端参数传递，但尚未在自动化测试中覆盖。
- 真实 SSH、真实网卡、NAT/防火墙场景未验证。
- ACK 丢失幂等、rename 后删 meta 前崩溃等 M3 故障注入尚未迁移成 M4 自动化测试。
- 尚未跑 10 GiB 文件。

**M5 更新（2026-12-11）**：上述未验证项已在 M5 补齐——真实 SSH/10 GiB、
物理 10GE、容器 NAT/防火墙，以及 ACK-loss/rename 故障 e2e；`--port-range`
也已有自动化测试。本节保留 M4 当时的状态记录。

## 下一步

M5 优先级：

1. 真实 SSH + 真实网卡 1 GiB/10 GiB 端到端基线。
2. 数据面瓶颈定位：阻塞线程 vs Tokio、socket buffer、checkpoint 策略。
3. 把 M3 的故障注入矩阵迁移到真实二进制，补 `--port-range` 自动化测试。
