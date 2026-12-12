# qsync v0.1.1 发布说明

qsync v0.1.1 在 v0.1.0 基础上增加传输进度行和 IPv4/IPv6 双栈数据监听。
控制协议版本不变；为获得双栈监听，接收端需要升级到 v0.1.1。

## 产物

| 文件 | 说明 |
|---|---|
| `qsync-v0.1.1-x86_64-unknown-linux-musl.tar.gz` | 静态链接二进制、许可证和文档 |
| `SHA256SUMS` | tarball 的 SHA-256 校验和 |

tarball 包含 `qsync`、`LICENSE-MIT`、`README.md`、`docs/user-guide.md` 和
本发布说明。

## 本版变更

- **进度行**：`qsync send` 每秒在 stderr 显示百分比、已传/总大小、速率和
  ETA；stderr 不是终端时每 10 秒或每跨过 10% 输出一行。只影响显示，不改变
  协议或重试行为。
- **IPv4/IPv6 双栈**：server 默认绑定 `[::]` 并清除 `IPV6_V6ONLY`，同一数据
  端口同时接受 IPv4 和 IPv6 连接；IPv6 不可用时回退 IPv4。远端 IPv6 地址写成
  `user@[2001:db8::10]:/data/dest.bin`。

## 安装

从 GitHub Release 下载并校验：

```bash
VERSION=v0.1.1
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
- 数据面 IPv4/IPv6 双栈监听；IPv6 字面量必须加方括号，接收端防火墙需放行
  同一数据端口的 IPv6 流量。

## 已知限制

- 只传单个普通文件；不支持目录、多文件、压缩、去重、增量同步。
- 不支持 TLS/QUIC/加密数据面、自动重连、NAT 穿透或服务发现。
- 不支持常驻 server、多传输复用或 `qsync receive`。
- 不做默认全文件校验；正确性依赖帧/chunk 校验和最终提交语义。
- 不保留源文件 mode/mtime/xattr。
- IPv6 双栈只在 loopback 自动化测试中验证；跨机 IPv6 路径、防火墙和 NAT
  场景尚未实测。
