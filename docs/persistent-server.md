# 常驻 TCP server 设计与边界

- **状态**：TCP-only 串行会话实现、自动化测试和真实 OpenSSH 跨机 10 GiB
  验证完成（2026-12-15）；node-agent 托管与性能对比待执行。
- **目标**：允许通过控制信道（免密 SSH）或外部进程启动一个常驻
  `qsync server`，串行服务多次 `qsync send`，再通过控制信道停止；不改变
  一次性 `qsync server --stdio` 的行为、控制协议和恢复语义。
- **非目标**：QUIC 常驻、并发会话或排队、控制面用户鉴权、配置热加载、
  自动重连、守护进程管理器/Web UI。

## 1. CLI 与生命周期

```text
# 前台常驻，由 node-agent / systemd / 容器直接托管
qsync server --control-socket /path/qsync.sock [--transport tcp] [server options]

# 通过 SSH 一次启动后台常驻进程，等待 ready 后输出 pid 和 socket
qsync server --start --control-socket /path/qsync.sock [server options]

# 通过 SSH 停止常驻进程
qsync server --stop --control-socket /path/qsync.sock

# 内部命令：把 stdin/stdout 转发到控制 socket，由 send 隔离调用
qsync server --attach --control-socket /path/qsync.sock

# 发送端复用常驻 server
qsync send src user@host:/dest --server-socket /path/qsync.sock
```

- 常驻模式只支持 `--transport tcp`；`--transport quic`/`both` 为配置错误
  （退出码 2）。
- `--start` 派生 detached 子进程（`setsid`，stdin/stdout/stderr 重定向到
  `/dev/null`），父进程轮询控制 socket 的 `ping` 就绪后打印
  `qsync server started: pid=... socket=...` 并退出；失败返回非零。日志由
  前台托管方式收集。
- `--start` 启动前和前台绑定前都会检查 socket：路径存在但不是 Unix socket
  时拒绝删除；socket 残留但连接被拒时清理重建；已可连接时报告已在运行。
- `--stop` 通过控制 socket 通知 server：停止接收新会话，取消当前活动会话，
  等待 worker 退出，关闭监听并删除 socket 后返回 `stopping`；中断传输保留
  `.part`/`.meta`，下次 send 可续传。外部也可以直接对前台进程发信号结束，
  残留 socket 由下次启动清理。
- `send --server-socket PATH` 时远端命令为
  `<remote_bin> server --attach --control-socket PATH`；SSH 目标、控制鉴权、
  数据面 `--data-path` 行为与现有模式一致。
- `--server-socket` 与 `--protocol quic` 冲突；`--port-range`、
  `--checkpoint-bytes`、`--checkpoint-interval`、`--idle-timeout` 等 server
  侧参数以常驻进程启动时为准，send 传入非默认值会报配置错误（退出码 2）。
  `--parallel`、`--chunk-size`、`--overwrite`、`--blake3` 仍按会话生效。

## 2. 控制 socket 与鉴权边界

- 只监听本机 Unix domain socket，不开放额外 TCP 控制端口；socket 权限
  0600，依赖 SSH 与本机用户权限隔离，不新增用户名/密码/token 控制鉴权。
- 控制 socket 上的内部操作使用短行文本：`ping`/`attach`/`stop`，应答
  `pong`/`stopping`；`attach` 成功后直接进入现有 JSON Lines 控制协议
  （协议版本仍为 v3），由常驻 server 发送每会话的 `ready`。
- 数据面仍使用每会话随机 token 的 `AUTH` 帧，与连接令牌隔离。
- 任何人能访问该 SSH 账号或同 UID 下的控制 socket，即可提交传输或覆盖
  目标文件；信任边界与现有 SSH 权限一致。node-agent/SSH 用户应使用同一
  运行用户，不要把 socket 放在其他用户可写的目录。

## 3. 会话与并发模型

- 常驻 server 采用单活动会话（串行）：
  - accept 线程处理控制连接；`attach` 时若已有活动会话，立即返回
    `ControlMessage::Error`（退出码 4，提示 busy），不排队等待。
  - 活动会话由独立 worker 线程执行；会话内控制 EOF/客户端断开触发取消，
    错误只结束当前会话，server 继续服务。
  - 每次会话生成新 token，并重新按启动参数 `--port-range` 绑定一个 TCP
    listener，`ready.tcp_port` 返回本会话端口；会话结束后关闭 listener。
    listener 启用 `SO_REUSEADDR`，单端口范围可连续复用。
  - 失败会话返回 error 后 worker 结束，下一次会话重新开始；同一目标的
    `.part`/`.meta` 串行访问不会并发争用。
- 控制连接关闭时：
  - 正常完成：worker 写出 `result` 后 shutdown 控制 socket，attach relay
    收到 EOF 退出，SSH 控制通道按既有 `ControlChannel::finish` 正常结束。
  - 取消/停止：worker 通过既有 cancel 标志终止数据面，已提交 checkpoint
    保留；`.part`/`.meta` 由既有续传逻辑恢复。

## 4. 兼容性

- 一次性 `qsync server --stdio` 路径、SSH 远端命令和 `send` 默认行为保持
  不变；控制协议版本仍为 v3。
- 常驻 server 只支持 TCP；需要 QUIC 时继续使用一次性 server。
- server 进程退出时删除控制 socket；异常退出残留的 socket 会在下次
  `server --control-socket`/`--start` 时按“存在但不可连接”清理。

## 5. 测试与待验证项

已完成：

- 单元测试：CLI 模式/参数冲突、`send --server-socket` 校验、attach 远端
  命令转义。
- e2e（fake SSH）：常驻 server 连续两次传输（不同文件+续传）、单端口重复
  绑定、busy 拒绝、stop 取消活动会话、`--start` 清理残留 socket 后传输、
  控制 socket 缺失错误；既有一次性 e2e 回归通过。
- 真实 OpenSSH 跨机验证（2026-12-15）：`--start`/`--stop`、socket 权限
  0600、重复 `--start` 拒绝、连续两次 10 GiB 传输及并发 busy 拒绝
  （退出码 4）、kill -9 sender 后续传、kill -9 server 后残留 socket 重启
  续传、`--stop` 中断后重启续传；所有目标 SHA-256 一致、无 sidecar 残留、
  一次性 `--stdio` 回归通过。
- 文档同步：用户指南、实现规格、路线图、AGENTS、文档索引和 CHANGELOG。

待执行：

- node-agent 进程托管与并发 server 实例（不同 socket/端口范围）的场景验证；
- 常驻模式性能对比（预期与一次性 server 相同，主要差异在进程复用和端口
  重绑开销）。
