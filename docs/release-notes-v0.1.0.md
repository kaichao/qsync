# qsync v0.1.0 发布说明

qsync v0.1.0 是首个发布版本，用于在两个 Linux x86_64 节点之间传输单个大文件
（目标 10 GB 以上）。传输使用多条 TCP 连接、BLAKE3 校验和 checkpoint，可在
中断或进程崩溃后重跑同一命令续传。

## 产物

| 文件 | 说明 |
|---|---|
| `qsync-v0.1.0-x86_64-unknown-linux-musl.tar.gz` | 静态链接二进制、许可证和文档 |
| `SHA256SUMS` | tarball 的 SHA-256 校验和 |

tarball 包含 `qsync`、`LICENSE-MIT`、`README.md`、`docs/user-guide.md` 和
本发布说明。

## 安装

从 GitHub Release 下载并校验：

```bash
VERSION=v0.1.0
BASE=https://github.com/kaichao/qsync/releases/download/$VERSION
curl -LO "$BASE/qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
curl -LO "$BASE/SHA256SUMS"
sha256sum -c SHA256SUMS
tar -xzf "qsync-$VERSION-x86_64-unknown-linux-musl.tar.gz"
install -m 0755 qsync /usr/local/bin/qsync
```

发送端和接收端应使用相同版本。接收端无法写入 `/usr/local/bin` 时，把二进制
放到用户目录，并通过 `--remote-bin` 指定绝对路径。

验证安装：

```bash
qsync --version
qsync send --help
```

## 快速开始

```bash
qsync send /data/source.bin user@node01:/data/dest.bin \
  --port-range 41000-41010 \
  --remote-bin /usr/local/bin/qsync
```

接收端不需要手工启动 `qsync server`；`qsync send` 会通过 SSH 启动一次性
server。数据端口段必须从发送端可达。完整步骤见
[用户指南](user-guide.md)。

## 支持平台与边界

- Linux x86_64，静态 musl 二进制。
- 控制面使用外部 OpenSSH。
- 可信局域网内的明文 TCP 数据面；不可信网络必须由 VPN 或受控隧道承载。
- 数据面 IPv4-only；IPv6 目标写法可以解析，但不会建立 IPv6 数据连接。

## 已知限制

- 只传单个普通文件；不支持目录、多文件、压缩、去重、增量同步。
- 不支持 TLS/QUIC/加密数据面、自动重连、NAT 穿透或服务发现。
- 不支持常驻 server、多传输复用或 `qsync receive`。
- 不做默认全文件校验；正确性依赖帧/chunk 校验和最终提交语义。
- 不保留源文件 mode/mtime/xattr。
