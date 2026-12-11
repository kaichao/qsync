# qsync

单文件、高吞吐、可断点续传的点对点文件传输工具。

当前状态：M4、M5 完成。M5 已完成容器真实 sshd 和 r01/r02 物理 10GE 的
1/10 GiB 基线、真实 SSH kill -9 续传、容器 NAT/防火墙验证，以及 ACK 丢失和
最终 rename 故障的自动化测试。物理 10 GiB 磁盘目标约 750 MiB/s，tmpfs 目标
达到 10GE 线速（约 1120 MiB/s）。M1/M2/M3 原型保留用于实验。

## 文档

- [文档索引](docs/README.md)
- [设计启示](docs/qsync-design-insights.md)
- [v0.1 实现规格](docs/v0.1-implementation-spec.md)
- [项目目录规划](docs/project-layout.md)
- [编码代理规范](AGENTS.md)

## 目录

```text
crates/qsync-core   数据平面库：chunk、调度、帧协议、checkpoint、传输引擎
crates/qsync        生产二进制：CLI、SSH、JSON 控制协议、server
prototypes          M1/M2/M3 原型，不进入发布构建
experiments         实验配置、脚本、报告；原始结果不入库
scripts             开发与测试数据生成脚本
testdata            大文件测试数据（不入库）
```

## 构建

本机有 `rust:1.100.1` 镜像时，推荐用 Docker 编译，不要求宿主机安装 Rust：

```bash
docker build -t qsync:dev .
```

宿主机有 Rust 时也可以直接：

```bash
cargo build --release -p qsync
```

需要代理时给 builder 传参，代理不会进入运行镜像：

```bash
docker build \
  --build-arg HTTP_PROXY=http://10.255.129.20:8118 \
  --build-arg HTTPS_PROXY=http://10.255.129.20:8118 \
  -t qsync:dev .
```

原型/实验镜像：`proto-runtime`、`m1-runtime`、`m3-runtime`、`m5-runtime`。完整
target 列表和 M5 真实 sshd 镜像用法见 [项目目录规划](docs/project-layout.md) 和
[实验说明](experiments/README.md)。

## 快速开始

前提：

- 客户端已配置 SSH 免密认证，`ssh -o BatchMode=yes user@host true` 可以直接执行。
- 远端 `PATH` 中有 `qsync`，或用 `--remote-bin` 指定绝对路径。
- 客户端能直连 SSH 主机，以及 server 在 `ready` 中返回的数据端口。

```bash
qsync send ./test.bin user@host:/data/test.bin \
  --parallel 8 --chunk-size 16MiB
```

同一条命令重跑即可续传：目标同目录会保留 `test.bin.qsync.part` 和
`test.bin.qsync.meta`。meta 与源身份或参数不匹配时默认报错；确认放弃旧状态后加
`--overwrite`。

退出码：2 参数、3 SSH/启动、4 数据连接、5 目标/文件系统、6 协议/校验、7 源变化、
8 空间不足、9 版本/meta 不兼容、10 内部错误、130 Ctrl-C。

M4 的协议、loopback 验证和已知限制见
[M4 报告](experiments/reports/m4-ssh-integration.md)。M5 的容器网络基线、
并行度扫描、瓶颈结论和故障测试见 [M5 报告](experiments/reports/m5-baseline.md)；
物理 10GE 结果见 [M5 物理报告](experiments/reports/m5-physical.md)，NAT/防火墙
验证见 [M5 NAT 报告](experiments/reports/m5-nat.md)。

## 原型实验

M1 验证多 TCP 连接和缓冲区/分块吞吐；M2 加入 56 B 帧头、1 MiB 帧级 BLAKE3、
chunk 哈希和 `ACK_COMMIT`；M3 加入 `.part`/`.meta`、bitmap、checkpoint 和
kill -9 恢复。

```bash
# M1
docker build --target m1-runtime -t qsync-m1:dev .
./scripts/gen-testdata.sh 1G testdata/test-1G.bin
docker run --rm -v "$PWD/testdata:/data:ro" qsync-m1:dev \
  local --file /data/test-1G.bin --connections 8 --buffer-size 1MiB --chunk-size 16MiB

# M2
docker build --target proto-runtime -t qsync-proto:dev .
docker run --rm -v "$PWD/testdata:/data:ro" qsync-proto:dev \
  local --file /data/test-1G.bin --connections 8 --chunk-size 16MiB

# M3（必须使用非零随机数据）
dd if=/dev/urandom of=testdata/test-1G-random.bin bs=1m count=1024 conv=fsync
docker build --target m3-runtime -t qsync-m3:dev .
docker run --rm --tmpfs /out:rw,size=2g -v "$PWD/testdata:/data:ro" qsync-m3:dev \
  local --file /data/test-1G-random.bin --out /out/out.bin \
  --connections 8 --chunk-size 16MiB --checkpoint-bytes 64MiB
```

结果见 [M1](experiments/reports/m1-tcp-baseline.md)、
[M2](experiments/reports/m2-chunk-baseline.md)、
[M3](experiments/reports/m3-resume.md) 报告。

## 许可证

MIT。许可证全文见 [LICENSE-MIT](LICENSE-MIT)。
