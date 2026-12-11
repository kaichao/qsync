# qsync

单文件、高吞吐、可断点续传的点对点文件传输工具。

当前状态：v0.1 骨架 + M1 TCP 原型 + M2 帧/校验原型 + M3 断点续传原型。生产代码尚未实现。

## 文档

- [文档索引](docs/README.md)
- [设计启示](docs/qsync-design-insights.md)
- [v0.1 实现规格](docs/v0.1-implementation-spec.md)
- [项目目录规划](docs/project-layout.md)
- [编码代理规范](AGENTS.md)

## 目录

```text
crates/qsync-core   数据平面库：chunk、调度、帧协议、checkpoint、文件 I/O、TCP
crates/qsync        生产二进制：CLI、SSH、控制协议、server
prototypes          M1/M2/M3 原型，不进入发布构建
experiments         实验配置、脚本、报告；原始结果不入库
scripts             开发与测试数据生成脚本
testdata            大文件测试数据（不入库）
```

## 构建

本机有 `rust:1.100.1` 镜像时，推荐用 Docker 编译，不要求宿主机安装 Rust：

```bash
docker build -t qsync:dev .
docker build --target proto-runtime -t qsync-proto:dev .
docker build --target m3-runtime -t qsync-m3:dev .
```

M1 镜像在 M1 章节单独构建。完整 target 列表见
[项目目录规划](docs/project-layout.md)。

需要代理时给 builder 传参，代理不会进入运行镜像：

```bash
docker build \
  --build-arg HTTP_PROXY=http://10.255.129.20:8118 \
  --build-arg HTTPS_PROXY=http://10.255.129.20:8118 \
  -t qsync:dev .
```

宿主机有 Rust 时，也可以直接
`cargo build --release -p qsync-prototypes --bin m1-tcp --bin m2-chunk --bin m3-resume`。

## 原型快速开始

### M1：多 TCP 连接基线

```bash
./scripts/gen-testdata.sh 1G testdata/test-1G.bin
docker build --target m1-runtime -t qsync-m1:dev .
docker run --rm -v "$PWD/testdata:/data:ro" qsync-m1:dev \
  local --file /data/test-1G.bin --connections 8 --buffer-size 1MiB --chunk-size 16MiB
```

M1 只验证多连接、buffer/chunk 和吞吐，不做 SSH、断点续传、哈希。
结果见 [M1 报告](experiments/reports/m1-tcp-baseline.md)。

### M2：帧与校验

M2 加入 56 B 帧头、1 MiB 帧级 BLAKE3、每 chunk 哈希和 `ACK_COMMIT`：

```bash
docker run --rm -v "$PWD/testdata:/data:ro" qsync-proto:dev \
  local --file /data/test-1G.bin --connections 8 --chunk-size 16MiB
```

默认在传输后校验全文件和 chunk 哈希；原型调参参数见
[prototypes/README.md](prototypes/README.md)。
结果见 [M2 报告](experiments/reports/m2-chunk-baseline.md)。

### M3：断点续传

M3 增加 `.qsync.part` / `.qsync.meta`、bitmap 和 checkpoint：先
`fdatasync` 数据，再原子更新 meta，最后才回 `ACK_COMMIT`；最终执行 fsync、
rename、目录 fsync 并删除 meta。

```bash
# 正确性测试使用非零数据；全零文件的所有 chunk 哈希相同。
dd if=/dev/urandom of=testdata/test-1G-random.bin bs=1m count=1024 conv=fsync
docker run --rm --tmpfs /out:rw,size=2g -v "$PWD/testdata:/data:ro" qsync-m3:dev \
  local --file /data/test-1G-random.bin --out /out/out.bin \
  --connections 8 --chunk-size 16MiB --checkpoint-bytes 64MiB
```

M3 原型仍用 `READY` 行传递 resume bitmap，尚未接入 SSH 控制协议。
kill -9 恢复实验入口见 [experiments/README.md](experiments/README.md)，结果见
[M3 报告](experiments/reports/m3-resume.md)。

## 许可证

MIT。许可证全文见 [LICENSE-MIT](LICENSE-MIT)。
