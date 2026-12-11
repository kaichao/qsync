# AGENTS.md

本文件是 qsync 仓库的根级编码代理规范，适用于 Claude Code、Codex 及其他编码工具。
根目录只保留这一份 AGENTS.md；除非未来某个子树出现明显不同的规则，不要新增子
AGENTS.md。`CLAUDE.md` 只负责把本文件导入 Claude Code。

## 1. 先读文档

按顺序阅读：

1. `README.md`：当前状态和可运行命令。
2. `docs/README.md`：文档索引和阶段状态。
3. `docs/v0.1-implementation-spec.md`：协议、CLI、meta/checkpoint 和验收标准。
4. `docs/project-layout.md`：目录边界和多阶段原型规则。
5. `experiments/reports/m3-resume.md`：最近一次实验结论和已知限制。

## 2. 项目目标与边界

qsync 是单文件、高吞吐、可断点续传的点对点传输工具，目标文件为 10 GB 以上。
当前包含 v0.1 架构骨架、M1/M2/M3 原型；M4 尚未实现。

必须保持的边界：

- 只传单个普通文件；不做目录、多文件、递归同步、压缩、去重或增量差异。
- v0.1 数据面是可信局域网内的明文 TCP；不做 TLS、QUIC、加密。
- 不做常驻守护进程、Web UI、自动并行度探测或运行时自适应调参。
- 生产代码只有 `crates/qsync-core`（数据平面库）和 `crates/qsync`（CLI/SSH/server）。
- `qsync-core` 不得依赖 `clap`、SSH、进程管理或 CLI 逻辑。
- `prototypes/` 和 `experiments/` 不进入发布构建。
- 不新增插件框架、传输工厂、协议注册表或无明确复用需求的 crate。

## 3. 当前阶段

已完成：

- M1：多 TCP 连接吞吐基线，`prototypes/src/bin/m1_tcp.rs`。
- M2：56 B 帧、BLAKE3、chunk 哈希、调度、ACK，`m2_chunk.rs`。
- M3：`.part`/`.meta`、bitmap、checkpoint、kill -9 恢复，`m3_resume.rs`。

下一步是 M4：把 M3 的 checkpoint/bitmap 接入 SSH JSON 控制协议和真实
`crates/qsync` 二进制。M3 的 `READY` 行传递 bitmap 只是原型控制面，不是最终协议。

M3 已知限制：

- 未接入 SSH 控制协议。
- 最终替换使用检查后 `std::fs::rename`，未使用 `renameat2(RENAME_NOREPLACE)`。
- “rename 后、删 meta 前崩溃”分支已实现但未做故障注入。
- ACK 丢失幂等路径是手工验证，未自动化。
- 每 chunk 阻塞 ACK 的提交模型较简单，M5 再评估批量 ACK。

## 4. 构建与测试

宿主机不一定安装 Rust。优先使用已有 Docker 工具镜像 `qsync-builder-tools:dev`。
`rust-toolchain.toml` 请求 stable，而镜像未默认安装 rustfmt/clippy，因此需要显式
`RUSTUP_TOOLCHAIN=1.100.1`。

```bash
# 格式检查
docker run --rm -e RUSTUP_TOOLCHAIN=1.100.1 \
  -v "$PWD:/src" -w /src qsync-builder-tools:dev \
  cargo fmt --all -- --check

# clippy + 测试
docker run --rm -e RUSTUP_TOOLCHAIN=1.100.1 \
  -e CARGO_TARGET_DIR=/target \
  -v "$PWD:/src" -v qsync-target:/target -w /src qsync-builder-tools:dev \
  cargo clippy --workspace --all-targets -- -D warnings

docker run --rm -e RUSTUP_TOOLCHAIN=1.100.1 \
  -e CARGO_TARGET_DIR=/target \
  -v "$PWD:/src" -v qsync-target:/target -w /src qsync-builder-tools:dev \
  cargo test --workspace
```

Docker 原型/生产镜像：

```bash
docker build --target proto-runtime -t qsync-proto:dev .
docker build --target m3-runtime -t qsync-m3:dev .
docker build -t qsync:dev .
```

构建需要代理时，给 builder 传 `HTTP_PROXY`/`HTTPS_PROXY` 构建参数；代理不应进入
运行镜像。

Python 实验脚本使用隔离模式：

```bash
python3 -I experiments/scripts/run_m3_resume.py \
  experiments/configs/m3-resume.json --skip-build
```

## 5. 协议与 checkpoint 不变量

- 数据帧头固定 56 B；最大 payload 1 MiB；默认 chunk 16 MiB。
- 帧 checksum 是 `BLAKE3-256(payload)`；chunk 哈希由该 chunk 各帧的 32 B checksum
  顺序增量计算，不要对同一份 payload 做第二次全量哈希。
- 默认每连接最多 2 个未 commit chunk；不要无界预读或整 chunk 缓冲。
- 接收端只有在 `fdatasync(.part)` 和 meta 原子持久化都完成后，才能发送
  `ACK_COMMIT`。顺序必须是：数据同步 → bitmap/hash 更新 → meta 写入 → ACK。
- 最终提交：强制提交全部 pending → fsync `.part` → rename → fsync 目录 →
  删除 `.meta` → 再次 fsync 目录。
- 已提交 chunk 再次到达时必须幂等：不重写数据，仍回 ACK。
- 续传必须校验 meta 的 magic/version/长度/checksum/源身份；不匹配时拒绝或由
  `--overwrite` 显式清理。
- 修改协议常量、meta 布局或恢复语义时，同步更新 `docs/v0.1-implementation-spec.md`、
  测试和相关实验报告。

## 6. 代码风格

- Rust edition 2024；workspace MSRV 1.85；不要使用高于 MSRV 的 API。
- 许可证为 MIT。
- 代码注释用英文，文档用中文；用户沟通用中文，先给结论。
- 优先 `std` 和已有依赖；新增依赖必须有明确理由。
- 错误处理用 `Result`，不要用 `unwrap` 处理外部输入或 I/O 路径。
- 保持内存有界：每个 worker 只持有固定大小 buffer，不持有整个 chunk。
- 性能相关改动必须有实验或明确瓶颈依据；不要凭感觉改默认值。
- 非平凡改动先列步骤并等待用户确认。

## 7. 实验与测试数据

- `experiments/configs/`、`experiments/scripts/`、`experiments/reports/` 入库。
- `experiments/results/`、`testdata/` 中的大文件、`target/`、`tmp/`、Python
  `__pycache__` 不入库。
- 实验前跑一次丢弃的 warm-up；协议/校验开销用 tmpfs 隔离；磁盘实验只做端到端
  验证。
- M1/M2 的全零测试数据只适合吞吐测量。M3 的续传/位置校验必须使用非零随机数据，
  因为全零文件的每个 chunk 哈希相同，无法发现 chunk 位置错误。
- 实验报告记录 config、raw results 路径、host、命令、中位数/min/max 和结论。

## 8. Git 与工作区

- 用户自己管理暂存区和提交；代理不得执行 `git add`、`git commit`、`git reset`、
  `git restore`、`git push`，也不得修改 `.git/config` 或 remote。
- 只读查询允许：`git status`、`git log`、`git diff`、`git remote -v`。
- 不删除或改写用户的测试数据、实验原始结果或未提交文件，除非用户明确要求。
- 仓库使用 SSH 方式推送到 GitHub：`git@github.com:kaichao/qsync.git`。

## 9. M4 开始前的检查

1. M3 的 checkpoint 顺序和恢复测试仍通过。
2. 控制协议以 spec 第 5 节为准：JSON Lines、`ready/file_info/config/error/finish/result`。
3. resume bitmap 从 `config` 消息进入 client，不再依赖 `READY` 行。
4. 认证 token、数据连接 AUTH、错误码和进程退出码按 spec 映射。
5. 先在 loopback 做真实二进制端到端测试，再扩展到多连接和 1 GiB 文件。
