# ddns-upgrade

为 [jeessy2/ddns-go](https://github.com/jeessy2/ddns-go) 编写的第三方交互式升级工具。使用 Rust 编写，提供 Linux x86_64 静态可执行程序。输入目标版本后，先备份当前配置和程序，再下载和验证官方安装包。重启检查失败时自动尝试回滚。

## 快速开始

[下载 Linux AMD64 压缩包](./dist/ddns-upgrade-linux-amd64.tar.gz) · [查看 SHA-256](./dist/SHA256SUMS)

请保持原 ddns-go 运行。在自己的工作目录执行以下命令。独立进程请用原运行账号。系统级 `ddns-go.service` 请用 root 运行升级工具，或在最后一条命令前加 `sudo`。

```bash
wget -O ddns-upgrade-linux-amd64.tar.gz https://raw.githubusercontent.com/msycn/ddns-upgrade/main/dist/ddns-upgrade-linux-amd64.tar.gz &&
echo '72b2982cc2ff9f42c1751588d8cc596e2ac059cf3d10defb5c614b26595a3408  ddns-upgrade-linux-amd64.tar.gz' | sha256sum -c - &&
tar -xzf ddns-upgrade-linux-amd64.tar.gz ddns-upgrade &&
./ddns-upgrade
```

输入 `6.18.5` 或 `v6.18.5` 后按回车。直接回车取消。上面的下载命令仅解出升级工具。需要完整说明、源码和第三方许可时，可解压整个安装包。

## 使用方式

默认程序路径为 `/opt/ddns-go/ddns-go`。升级工具的版本为 1.0.0，目标 ddns-go 的版本由你输入。

| 命令 | 作用 |
| --- | --- |
| `./ddns-upgrade` | 交互输入版本 |
| `./ddns-upgrade 6.18.5` | 直接指定正式版本 |
| `./ddns-upgrade --dir /usr/local/bin` | 指定 ddns-go 所在目录 |
| `./ddns-upgrade --help` | 查看帮助 |

## 升级与恢复

1. 校验正在运行的进程及配置路径。优先识别启动参数 `-c` 和 `-c=`，否则使用原进程主目录下的 `.ddns_go_config.yaml`。
2. 在安装目录创建独立的 `.backup-` 备份目录，先写入 `config.yaml`，再备份 `ddns-go`，回读校验。备份中可能有 DNS 凭据，请不要公开。
3. 下载对应版本的官方校验清单及安装包，检查 SHA-256、文件类型和程序版本。准备完成前，原进程继续运行。
4. 原子替换程序，重启原 systemd 服务或使用原启动参数、工作目录和环境重新启动独立进程。独立进程后台日志写入本次备份目录的 `run.log`。
5. 检查进程、监听地址和配置内容。失败时尝试恢复原程序和配置。若新版自动改写了配置，将尝试把改写内容另存为 `config.after.yaml`。

升级期间请暂停编辑配置。工具跳过相同版本，拒绝降级。需要自动迁移配置的版本可能触发回滚。升级后请在 ddns-go 管理界面确认下一次 DNS 同步。

## 适用范围与构建

适用于单实例的 Linux x86_64 原生二进制安装。需要可读的 `/proc`、可写的安装目录以及 GitHub 下载权限。独立进程模式需要 Linux 内核支持 pidfd。工具不接管容器、其他进程管理器或符号链接安装。断电和强制终止可能中断回滚。

已用隔离的测试配置验证 6.18.3 升至 6.18.4、6.18.4 升至 6.18.5。systemd 路径采用模拟服务测试。未使用真实 DNS 凭据。

在 Linux x86_64 上使用 Rust、Cargo、musl 目标及适用的 C 编译器构建。

```bash
cargo test --locked
cargo build --release --locked --target x86_64-unknown-linux-musl
```

可选的模拟 systemd 集成测试需将 `DDNS_TEST_6184` 和 `DDNS_TEST_6185` 设置为本地已校验的对应官方程序路径，再运行 `cargo test --locked -- --include-ignored`。测试脚本仅用于本地测试。
