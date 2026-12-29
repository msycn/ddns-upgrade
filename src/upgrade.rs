//! 事务顺序：核对实例、备份并落盘、联网校验、原子替换、重启检查、失败回滚。
use crate::{
    Version,
    download::{self, digest},
    live::{self, Image, Live, Mode, Running, image},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, chown},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tempfile::Builder;

fn stamp() -> String {
    let raw = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm = std::mem::MaybeUninit::uninit();
    if unsafe { libc::localtime_r(&raw, tm.as_mut_ptr()) }.is_null() {
        return raw.to_string();
    }
    let tm = unsafe { tm.assume_init() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}
fn data(p: &Path) -> Result<Vec<u8>> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)
        .with_context(|| format!("无法读取 {}", p.display()))?;
    let m = f.metadata()?;
    let max = 128 * 1024 * 1024;
    ensure!(
        m.is_file() && m.len() > 0 && m.len() <= max,
        "文件为空、异常或超过 128 MiB"
    );
    let mut bytes = Vec::with_capacity(m.len() as usize);
    f.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == m.len(), "读取时文件大小发生变化");
    Ok(bytes)
}
fn save(p: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(mode)
        .open(p)
        .with_context(|| format!("无法写入 {}", p.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    ensure!(data(p)? == bytes, "文件回读校验失败 {}", p.display());
    Ok(())
}
fn sync_dir(p: &Path) -> Result<()> {
    File::open(p)?.sync_all()?;
    Ok(())
}

struct Owner {
    uid: u32,
    gid: u32,
    mode: u32,
}
impl Owner {
    fn from_file(p: &Path) -> Result<Self> {
        let m = p.symlink_metadata()?;
        ensure!(m.file_type().is_file(), "目标不是普通文件");
        Ok(Self {
            uid: m.uid(),
            gid: m.gid(),
            mode: m.mode() & 0o777,
        })
    }
    fn apply(&self, p: &Path) -> Result<()> {
        let f = File::open(p)?;
        let m = f.metadata()?;
        if self.uid != m.uid() || self.gid != m.gid() {
            chown(p, Some(self.uid), Some(self.gid))?;
        }
        fs::set_permissions(p, Permissions::from_mode(self.mode))?;
        f.sync_all()?;
        Ok(())
    }
}

struct Backup {
    dir: PathBuf,
    config: Vec<u8>,
    owner: Owner,
    old_hash: String,
    old_owner: Owner,
}
impl Backup {
    fn create(l: &Live, base: &Path) -> Result<Self> {
        let tmp = Builder::new()
            .prefix(&format!(".backup-{}-v{}-", stamp(), l.version))
            .tempdir_in(base)
            .context("无法在安装目录创建备份，请检查运行账号的写权限")?;
        fs::set_permissions(tmp.path(), Permissions::from_mode(0o700))?;
        let owner = Owner::from_file(&l.config)?;
        let config = data(&l.config)?;
        save(&tmp.path().join("config.yaml"), &config, 0o600)?;
        let old_owner = Owner::from_file(&l.bin)?;
        let old = data(&l.bin)?;
        save(&tmp.path().join("ddns-go"), &old, 0o700)?;
        let old_hash = digest(&old);
        let meta = format!(
            "ddns-go v{}\n程序 {}\n配置 {}\n原配置 UID {} GID {} 权限 {:o}\n程序 SHA-256 {}\n",
            l.version,
            l.bin.display(),
            l.config.display(),
            owner.uid,
            owner.gid,
            owner.mode,
            old_hash
        );
        save(&tmp.path().join("backup.txt"), meta.as_bytes(), 0o600)?;
        sync_dir(tmp.path())?;
        let dir = tmp.keep();
        sync_dir(base)?;
        Ok(Self {
            dir,
            config,
            owner,
            old_hash,
            old_owner,
        })
    }
    fn same(&self, p: &Path) -> bool {
        data(p).is_ok_and(|b| b == self.config)
    }
    fn restore_config(&self, p: &Path) -> Result<()> {
        if self.same(p) {
            return Ok(());
        }
        // 任何意外改写都另存一份，以便检查。原 YAML 按原权限恢复。
        if p.try_exists()? {
            let mut f = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(p)?;
            let m = f.metadata()?;
            ensure!(
                m.is_file() && m.len() <= 128 * 1024 * 1024,
                "配置文件状态异常，请检查备份"
            );
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes)?;
            if !bytes.is_empty() {
                save(&self.dir.join("config.after.yaml"), &bytes, 0o600)?;
            }
        }
        let base = p.parent().context("配置没有父目录")?;
        let temp = Builder::new().prefix(".ddns-config-").tempdir_in(base)?;
        let clean = temp.path().join("config.yaml");
        save(&clean, &self.config, 0o600)?;
        self.owner.apply(&clean)?;
        fs::rename(clean, p)?;
        sync_dir(base)?;
        ensure!(self.same(p), "配置恢复校验失败");
        Ok(())
    }
}

fn rollback(
    l: &Live,
    b: &Backup,
    previous: &Path,
    started: Option<&mut Running>,
    new_image: Image,
) -> Result<()> {
    // 未知第三方替换时不覆盖其文件。
    ensure!(
        image(&l.bin)? == new_image,
        "程序文件被其他进程替换，已保留备份"
    );
    let stop = l.stop_new(started);
    ensure!(
        image(previous)? == l.old.exe && digest(&data(previous)?) == b.old_hash,
        "原程序已发生变化，请从备份恢复"
    );
    fs::rename(previous, &l.bin)?;
    sync_dir(l.bin.parent().unwrap())?;
    stop?;
    b.restore_config(&l.config)?;
    let old = if l.old.alive() {
        l.old
    } else {
        l.launch(&b.dir.join("run.log"))?.proc
    };
    l.healthy(old, l.old.exe)?;
    ensure!(b.same(&l.config), "回滚后配置检查失败");
    Ok(())
}

fn apply(
    l: &Live,
    b: &Backup,
    base: &Path,
    version: Version,
    bytes: &[u8],
    cancel: &AtomicBool,
) -> Result<()> {
    let stage = Builder::new().prefix(".ddns-stage-").tempdir_in(base)?;
    fs::set_permissions(stage.path(), Permissions::from_mode(0o700))?;
    let fresh = stage.path().join("ddns-go");
    let previous = stage.path().join("previous");
    save(&fresh, bytes, 0o700)?;
    ensure!(
        live::version(&fresh, live::euid(), unsafe { libc::getegid() })? == version,
        "程序自报版本号与目标不一致"
    );
    b.old_owner.apply(&fresh)?;
    let new_image = image(&fresh)?;
    let hash = digest(bytes);
    fs::hard_link(&l.bin, &previous).context("无法准备本地回滚文件")?;
    sync_dir(stage.path())?;
    l.verify_old()?;
    ensure!(
        b.same(&l.config) && digest(&data(&l.bin)?) == b.old_hash,
        "备份完成后原文件发生变化，已取消替换"
    );
    ensure!(
        image(&previous)? == l.old.exe && digest(&data(&fresh)?) == hash,
        "文件身份发生变化，已取消升级"
    );
    ensure!(!cancel.load(Ordering::Relaxed), "操作已取消");
    println!("[3/4] 校验通过。正在原子替换并重启 ddns-go…");
    let log = b.dir.join("run.log");
    let mut started = None;
    fs::rename(&fresh, &l.bin).context("原子替换失败，旧程序未停止")?;
    // 从此处开始，所有普通错误都必须进入回滚。切换期间不依赖终端连接。
    let run = (|| -> Result<u32> {
        sync_dir(base)?;
        if matches!(l.mode, Mode::Manual) {
            l.old.stop()?;
        }
        started = Some(l.launch(&log)?);
        let proc = started.as_ref().unwrap().proc;
        let _ = writeln!(
            std::io::stdout(),
            "[4/4] 正在核对新进程、监听地址和原配置，请稍候…"
        );
        l.healthy(proc, new_image)?;
        ensure!(
            digest(&data(&l.bin)?) == hash,
            "已安装文件与校验通过的程序不一致"
        );
        ensure!(
            b.same(&l.config),
            "启动后配置内容变化，为保护原配置将恢复旧版"
        );
        ensure!(!cancel.load(Ordering::Relaxed), "收到取消请求");
        Ok(proc.pid)
    })();
    match run {
        Ok(pid) => {
            let _ = writeln!(
                std::io::stdout(),
                "升级成功  v{} → v{}   PID {}\n已确认配置文件内容未变。",
                l.version,
                version,
                pid
            );
            if matches!(l.mode, Mode::Manual) {
                let _ = writeln!(std::io::stdout(), "后台日志  {}", log.display());
            }
            Ok(())
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "升级检查失败，正在回滚。");
            match rollback(l, b, &previous, started.as_mut(), new_image) {
                Ok(()) => bail!("{e:#}。已恢复 v{} 和原配置。", l.version),
                Err(r) => bail!(
                    "{e:#}。回滚未能确认成功，原因是 {r:#}。请检查备份 {}",
                    b.dir.display()
                ),
            }
        }
    }
}

pub fn run(
    directory: &Path,
    version: Version,
    cancel: &AtomicBool,
    mode: Option<&str>,
) -> Result<()> {
    let base = directory
        .canonicalize()
        .with_context(|| format!("找不到安装目录 {}", directory.display()))?;
    ensure!(base.is_dir(), "--dir 参数必须指向安装目录");
    let lock = File::open(&base)?;
    lock.try_lock()
        .context("无法获得目录锁，可能已有升级进程在运行")?;
    let l = Live::discover(base.join("ddns-go"))?;
    println!("当前版本  v{}    目标版本  v{}", l.version, version);
    println!(
        "启动方式  {}    PID {}",
        match l.mode {
            Mode::Manual => "独立进程",
            Mode::Systemd(_) => "systemd",
        },
        l.old.pid
    );
    println!("配置文件  {}", l.config.display());
    if mode.is_some() && version <= l.version {
        println!("没有更新。");
        return Ok(());
    }
    if mode == Some("--check-only") {
        println!("有新版 v{version}，运行 ddns-upgrade --auto 安装。");
        return Ok(());
    }
    ensure!(version >= l.version, "目标版本比当前版本低，已取消降级");
    if version == l.version {
        println!("已是目标版本，未替换文件或重启。");
        return Ok(());
    }
    ensure!(!cancel.load(Ordering::Relaxed), "操作已取消");
    let b = Backup::create(&l, &base).context("备份未完成，未下载或停止原进程")?;
    println!(
        "[1/4] 已备份并逐字节核对配置和旧程序。\n备份目录  {}",
        b.dir.display()
    );
    ensure!(!cancel.load(Ordering::Relaxed), "操作已取消");
    println!("[2/4] 正在下载 GitHub 官方 v{version} 安装包并核对 SHA-256…");
    let payload =
        download::package(version, cancel).context("下载或校验失败，原程序未停止，备份已保留")?;
    apply(&l, &b, &base, version, &payload, cancel)
}

#[cfg(test)]
mod integration {
    use super::*;
    use std::process::{Command, Stdio};
    #[test]
    #[ignore = "需要两份官方测试程序 DDNS_TEST_6184 和 DDNS_TEST_6185"]
    fn simulated_systemd() -> Result<()> {
        let old = std::env::var_os("DDNS_TEST_6184").context("DDNS_TEST_6184")?;
        let new = data(Path::new(
            &std::env::var_os("DDNS_TEST_6185").context("DDNS_TEST_6185")?,
        ))?;
        for fail in [false, true] {
            let sandbox = Builder::new().prefix("ddns-fixture-").tempdir()?;
            let base = sandbox.path();
            let bin = base.join("ddns-go");
            fs::copy(&old, &bin)?;
            let config = base.join("config.yaml");
            let original = b"dnsconf: []\n# test only\n";
            fs::write(&config, original)?;
            let ctl = base.join("mockctl");
            save(&ctl, include_bytes!("../tests/mock-ctl.sh"), 0o700)?;
            fs::write(base.join(".ddns-test"), b"ok")?;
            let mut original_child = Command::new(&bin)
                .args(["-noweb", "-c", "config.yaml", "-dns", "127.0.0.1:1"])
                .current_dir(base)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            let mut fixture = tempfile::NamedTempFile::new_in(base)?;
            write!(fixture, "{}", original_child.id())?;
            fixture.persist(base.join("mainpid"))?;
            let verify = (|| -> Result<()> {
                std::thread::sleep(std::time::Duration::from_millis(150));
                let mut l = Live::discover(bin.clone())?;
                l.mode = Mode::Systemd(ctl.clone());
                let b = Backup::create(&l, base)?;
                if fail {
                    fs::write(base.join("fail-once"), b"yes")?;
                }
                let r = apply(
                    &l,
                    &b,
                    base,
                    Version(6, 18, 5),
                    &new,
                    &AtomicBool::new(false),
                );
                if fail {
                    let msg = format!("{:#}", r.unwrap_err());
                    ensure!(msg.contains("已恢复 v6.18.4"), "{}", msg);
                    ensure!(data(&bin)? == data(Path::new(&old))?, "未恢复旧版");
                    ensure!(
                        data(&b.dir.join("config.after.yaml"))? == b"modified: true\n",
                        "未保留配置变更"
                    );
                } else {
                    r?;
                    ensure!(data(&bin)? == new, "没有换成新版");
                }
                ensure!(data(&config)? == original, "配置变化");
                Ok(())
            })();
            let _ = Command::new(&ctl).arg("stop").status();
            let _ = original_child.kill();
            let _ = original_child.wait();
            verify?;
        }
        Ok(())
    }
}
