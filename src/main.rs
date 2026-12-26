#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
compile_error!("此工具只支持 Linux x86_64");
mod download;
mod live;
mod upgrade;
mod version;

use anyhow::{Context, Result, bail};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    flag,
};
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};
use version::Version;

fn main() {
    if let Err(e) = start() {
        let _ = writeln!(io::stderr(), "升级未完成  {e:#}");
        std::process::exit(1);
    }
}
fn start() -> Result<()> {
    let mut dir = PathBuf::from("/opt/ddns-go");
    let mut it = env::args_os().skip(1);
    let mut target = None;
    while let Some(arg) = it.next() {
        match arg.to_str().context("参数编码无效")? {
            "--dir" => dir = PathBuf::from(it.next().context("--dir 后缺少安装目录")?),
            "--help" | "-h" => {
                println!(
                    "ddns-upgrade 1.0.0 · Linux x86_64\n用法  ddns-upgrade [--dir 安装目录] [版本号]\n默认升级 /opt/ddns-go/ddns-go。请保持原进程运行。\n未传版本号时交互输入，例如 6.18.5 或 v6.18.5。\n先备份已生效的配置和旧程序，再从 GitHub 下载指定正式版。\n独立进程请使用原运行账号。systemd 模式需要 root 权限。"
                );
                return Ok(());
            }
            "--version" => {
                println!("ddns-upgrade {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            s if !s.starts_with('-') && target.is_none() => target = Some(s.parse::<Version>()?),
            _ => bail!("参数无效，请运行 ddns-upgrade --help"),
        }
    }
    println!("ddns-go 升级工具  ·  Linux x86_64");
    let goal = match target {
        Some(v) => v,
        None => {
            print!("请输入目标版本号（例如 6.18.5），按回车升级  ");
            io::stdout().flush()?;
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            if line.trim().is_empty() {
                println!("已取消，未进行任何更改。");
                return Ok(());
            }
            line.parse()?
        }
    };
    let cancel = Arc::new(AtomicBool::new(false));
    for signum in [SIGINT, SIGTERM, SIGHUP] {
        flag::register(signum, Arc::clone(&cancel))?;
    }
    unsafe {
        libc::umask(0o077);
    }
    upgrade::run(&dir, goal, &cancel)
}
