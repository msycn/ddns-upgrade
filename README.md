# ddns-upgrade 1.1.0

这是用于 Linux x86_64 的静态 Rust 程序，适用于独立运行的 ddns-go 和由系统级 ddns-go.service 管理的二进制安装。升级工具和 ddns-go 是两个独立文件。请保留 ddns-go 原文件及其配置，保持原进程运行。

## 运行

将压缩包放在服务器上自己的工作目录中。用启动 ddns-go 的原账号执行以下命令，该账号需要安装目录的写权限。若由 systemd 管理，请以 root 身份运行升级工具。

```bash
tar -xzf ddns-upgrade-linux-amd64.tar.gz
sha256sum -c ddns-upgrade-files/SHA256SUMS
./ddns-upgrade
```

输入 6.18.5 或 v6.18.5 后按回车。直接回车会取消。程序默认查找 /opt/ddns-go/ddns-go，安装目录不同可使用参数 --dir。以下示例直接指定版本。

```bash
./ddns-upgrade --dir /opt/ddns-go 6.18.5
```

同一版本跳过升级。低于当前版本、测试版标签、运行实例不唯一、无法确认配置或没有官方校验值时会退出。程序不会注册新服务，也不会改写开机自启动设置。请勿在升级期间编辑配置或同时运行其他更新程序。

## 备份、校验与恢复

1. 核对文件身份与运行进程。优先读取实际启动参数 -c 或 -c=，相对路径以原工作目录为基准。未指定路径时，使用原进程 HOME 下的 .ddns_go_config.yaml。
2. 在安装目录创建权限 0700 的隐藏备份目录，以 .backup- 开头并带有时间、旧版本和随机后缀。先保存原配置 config.yaml，再保存旧程序 ddns-go 和说明文件 backup.txt。回读校验通过后才访问网络。备份包含 DNS 凭据，请勿公开。
3. 使用 HTTPS 从 https://github.com/jeessy2/ddns-go/releases 下载指定版本的 checksums.txt 和 Linux x86_64 压缩包。核对准确文件名、SHA-256、可执行文件类型和程序自报版本。下载或校验失败时保留备份，原进程继续运行。
4. 在安装目录内原子替换程序。systemd 模式重启原服务。独立进程模式使用原参数、环境和工作目录在后台重新启动，输出写入本次备份目录中的 run.log。请保留正在使用的日志文件，定期检查磁盘空间。
5. 检查进程持续运行 5 秒、程序文件身份、原 TCP 监听地址、配置路径和配置字节。启动失败或配置被改写时自动尝试恢复旧程序和配置。发生改写时尽可能将新内容另存为 config.after.yaml。需要强制迁移配置的版本可能触发回滚。

备份路径会显示在终端，可在安装目录运行 ls -lad .backup-* 查看。升级成功后，请在 ddns-go 管理页查看下一次 DNS 同步。进程检查无法验证真实 DNS 账号和外部记录。断电、强制结束升级程序等情况可能中断回滚，发生异常时请保留备份和终端提示。

## 范围

需要可访问的 Linux /proc、可写的本地安装目录和 GitHub 官方发布资源。独立进程模式需要内核支持 pidfd，建议 Ubuntu 20.04 或更高版本的标准内核。程序不接管 Docker、其他进程管理器、多个共用同一可执行文件的实例或符号链接安装。无需在服务器安装 Rust、curl 或 wget。

## 源码和测试

source 目录包含完整 Rust 源码、Cargo 锁文件和隔离测试。程序的 Linux x86_64 musl 版本已预编译。源代码可在已有 Rust、Cargo、musl 目标和适用 C 编译器的 Linux 构建环境中编译。

```bash
cd ddns-upgrade-files/source
cargo test --locked
cargo build --locked --release --target x86_64-unknown-linux-musl
```

测试机器使用 Rust 1.101.0。默认单元测试覆盖版本输入、校验清单和无效压缩包。可选的模拟 systemd 集成测试需要设置 DDNS_TEST_6184 和 DDNS_TEST_6185，使其分别指向本地已校验的 6.18.4 与 6.18.5 官方程序，然后运行 cargo test --locked -- --include-ignored。模拟脚本仅供测试，正式升级程序不会调用它。

附带的校验清单用于核对解压后的可执行文件，第三方依赖许可位于 licenses 目录。本包不包含 ddns-go 本体或任何用户数据。

## 每周自动升级

保持 ddns-go 正在运行。解压后执行以下命令，适用于 /opt/ddns-go 下的 root 独立进程或 ddns-go.service。使用受信任的安装目录，仅允许管理员写入。非 root 独立进程请用原账号手动运行，不要直接启用此 root 定时器。

```bash
sudo ./ddns-upgrade --check-only
sudo ./install-weekly.sh
sudo ddns-upgrade --auto
```

--check-only 只查询。--auto 比较 GitHub 最新正式版，允许跨大版本升级。相同或更旧时不重启。每周一服务器本地时间 04:00 检查，关机错过时开机补查。独立进程仍需自行设置开机启动。定时器不会启动已停止的 ddns-go。
查看日志用 `sudo journalctl -u ddns-upgrade.service -n 50`，关闭用 `sudo systemctl disable --now ddns-upgrade.timer`。
