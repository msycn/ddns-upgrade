//! 识别原进程并保持其启动方式、工作目录、用户身份和参数。
use crate::Version;
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const UNIT: &str = "ddns-go.service";
pub fn euid() -> u32 {
    unsafe { libc::geteuid() }
}
type Env = BTreeMap<OsString, OsString>;
pub type Image = (u64, u64);
pub fn image(p: &Path) -> Result<Image> {
    let m = p.metadata()?;
    Ok((m.dev(), m.ino()))
}
fn proc_path(p: u32, f: &str) -> PathBuf {
    PathBuf::from(format!("/proc/{p}/{f}"))
}

pub fn unique(bin: Image) -> Result<u32> {
    let mut hits = vec![];
    for d in fs::read_dir("/proc")?.flatten() {
        let Ok(pid) = d.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if image(&d.path().join("exe")).ok() == Some(bin) {
            hits.push(pid);
        }
    }
    ensure!(
        hits.len() == 1,
        "找到 {} 个匹配的运行实例。请确认 ddns-go 已启动、路径正确且只有一个实例，并使用原运行账号或管理员权限",
        hits.len()
    );
    Ok(hits[0])
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    born: u64,
    pub exe: Image,
}
impl Process {
    pub fn read(pid: u32) -> Result<Self> {
        ensure!(pid > 1, "无效的进程号");
        let stat = fs::read_to_string(proc_path(pid, "stat"))?;
        let tail = stat.rsplit_once(')').context("无法读取进程状态")?.1;
        let born = tail
            .split_ascii_whitespace()
            .nth(19)
            .context("缺少进程启动时间")?
            .parse()?;
        Ok(Self {
            pid,
            born,
            exe: image(&proc_path(pid, "exe"))?,
        })
    }
    pub fn alive(&self) -> bool {
        Self::read(self.pid).ok() == Some(*self)
    }
    pub fn stop(&self) -> Result<()> {
        if !self.alive() {
            return Ok(());
        }
        // pidfd 将信号发给原进程，防止 PID 重用误停其他服务。
        let n = unsafe { libc::syscall(libc::SYS_pidfd_open, self.pid, 0u32) };
        if n < 0 {
            return Err(io::Error::last_os_error()).context("内核无法创建 pidfd，未发送终止信号");
        }
        let fd = unsafe { OwnedFd::from_raw_fd(n as i32) };
        if !self.alive() {
            return Ok(());
        }
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd.as_raw_fd(),
                libc::SIGTERM,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            )
        };
        if rc < 0 && self.alive() {
            return Err(io::Error::last_os_error()).context("不能停止原进程");
        }
        for _ in 0..100 {
            if !self.alive() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!("旧进程没有正常退出，未强制结束")
    }
}

fn settings(pid: u32) -> Result<(PathBuf, Vec<OsString>, Env)> {
    let cwd = fs::read_link(proc_path(pid, "cwd"))?;
    ensure!(cwd.is_dir(), "运行目录已失效");
    let mut argv = fs::read(proc_path(pid, "cmdline"))?;
    if argv.last() == Some(&0) {
        argv.pop();
    }
    let args: Vec<_> = argv
        .split(|b| *b == 0)
        .skip(1)
        .map(|s| OsString::from_vec(s.to_vec()))
        .collect();
    let mut env = Env::new();
    for pair in fs::read(proc_path(pid, "environ"))?.split(|b| *b == 0) {
        if let Some(i) = pair.iter().position(|b| *b == b'=')
            && i > 0
        {
            env.insert(
                OsString::from_vec(pair[..i].to_vec()),
                OsString::from_vec(pair[i + 1..].to_vec()),
            );
        }
    }
    Ok((cwd, args, env))
}

fn config_path(cwd: &Path, args: &[OsString], env: &Env) -> Result<PathBuf> {
    let mut val = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let x = arg.as_bytes();
        if x == b"-c" || x == b"--c" {
            val = Some(PathBuf::from(it.next().context("缺少 -c 路径")?));
        } else if let Some(p) = x.strip_prefix(b"-c=").or_else(|| x.strip_prefix(b"--c=")) {
            val = Some(PathBuf::from(OsStr::from_bytes(p)));
        } else if matches!(
            x,
            b"-l" | b"--l" | b"-f" | b"--f" | b"-cacheTimes" | b"--cacheTimes" | b"-dns" | b"--dns"
        ) {
            it.next().context("启动参数缺失")?;
        } else {
            let s = arg.to_string_lossy();
            let flag = s.trim_start_matches('-').split('=').next().unwrap_or("");
            ensure!(
                !matches!(flag, "s" | "resetPassword" | "u" | "v" | "d" | ""),
                "发现不能安全重放的启动参数"
            );
        }
    }
    let cfg = match val {
        Some(p) => {
            ensure!(!p.as_os_str().is_empty(), "-c 路径为空");
            cwd.join(p)
        }
        None => {
            let home = PathBuf::from(
                env.get(OsStr::new("HOME"))
                    .context("进程没有 HOME 且未指定 -c，无法确定配置路径")?,
            );
            ensure!(home.is_absolute(), "HOME 不是绝对路径");
            home.join(".ddns_go_config.yaml")
        }
    };
    let cfg = cfg
        .canonicalize()
        .with_context(|| format!("配置文件不存在或路径不可访问 {}", cfg.display()))?;
    let m = cfg.metadata()?;
    ensure!(
        m.is_file() && m.len() > 0 && m.len() <= 64 * 1024 * 1024,
        "配置文件为空、过大或不是普通文件"
    );
    Ok(cfg)
}

pub fn listeners(pid: u32) -> Result<BTreeSet<String>> {
    let mut sockets = BTreeSet::new();
    for fd in fs::read_dir(proc_path(pid, "fd"))?.flatten() {
        if let Ok(link) = fs::read_link(fd.path())
            && let Some(id) = link
                .to_string_lossy()
                .strip_prefix("socket:[")
                .and_then(|s| s.strip_suffix(']'))
        {
            sockets.insert(id.to_owned());
        }
    }
    let mut addresses = BTreeSet::new();
    for file in ["net/tcp", "net/tcp6"] {
        let path = proc_path(pid, file);
        if file == "net/tcp6" && !path.try_exists()? {
            continue;
        }
        for line in fs::read_to_string(path)?.lines().skip(1) {
            let f: Vec<_> = line.split_ascii_whitespace().take(10).collect();
            if f.len() == 10 && f[3] == "0A" && sockets.contains(f[9]) {
                addresses.insert(f[1].to_owned());
            }
        }
    }
    Ok(addresses)
}
fn output(cmd: &mut Command, secs: u64) -> Result<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let until = Instant::now() + Duration::from_secs(secs);
    while child.try_wait()?.is_none() {
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            bail!("外部命令执行超时");
        }
        thread::sleep(Duration::from_millis(30));
    }
    Ok(child.wait_with_output()?)
}
pub fn version(exe: &Path, uid: u32, gid: u32) -> Result<Version> {
    let mut c = Command::new(exe);
    c.arg("-v").env_clear().env("HOME", "/").current_dir("/");
    if euid() == 0 && uid != 0 {
        c.gid(gid).uid(uid);
    }
    let out = output(&mut c, 6).context("无法读取 ddns-go 程序版本")?;
    ensure!(out.status.success(), "ddns-go -v 执行失败");
    std::str::from_utf8(&out.stdout)?
        .parse::<Version>()
        .context("ddns-go 返回了未知版本")
}

#[derive(Clone)]
pub enum Mode {
    Manual,
    Systemd(PathBuf),
}
fn unit_pid(ctl: &Path) -> Result<u32> {
    let res = output(
        Command::new(ctl).args(["show", "--property=MainPID", "--value", UNIT]),
        6,
    )?;
    ensure!(res.status.success(), "无法读取服务 MainPID");
    Ok(std::str::from_utf8(&res.stdout)?.trim().parse()?)
}
fn service(ctl: &Path, action: &str) -> Result<()> {
    let result = output(
        Command::new(ctl).args(["--no-ask-password", "--no-pager", action, UNIT]),
        120,
    )?;
    ensure!(result.status.success(), "systemctl {action} {UNIT} 未成功");
    Ok(())
}

pub struct Live {
    pub bin: PathBuf,
    pub config: PathBuf,
    pub old: Process,
    pub mode: Mode,
    pub version: Version,
    pub ports: BTreeSet<String>,
    cwd: PathBuf,
    args: Vec<OsString>,
    env: Env,
    umask: u32,
}
impl Live {
    pub fn discover(bin: PathBuf) -> Result<Self> {
        let bm = bin
            .symlink_metadata()
            .with_context(|| format!("找不到程序 {}", bin.display()))?;
        ensure!(
            bm.file_type().is_file() && bm.mode() & 0o111 != 0 && bm.mode() & 0o6000 == 0,
            "ddns-go 应是普通可执行文件，不能是符号链接或带有 setuid/setgid 位"
        );
        let exe = image(&bin)?;
        let pid = unique(exe)?;
        let old = Process::read(pid)?;
        ensure!(old.exe == exe, "程序已被替换，请重试");
        let procdir = proc_path(pid, "").metadata()?;
        let uid = procdir.uid();
        let ctl = PathBuf::from(if Path::new("/usr/bin/systemctl").exists() {
            "/usr/bin/systemctl"
        } else {
            "/bin/systemctl"
        });
        let cgroup = fs::read_to_string(proc_path(pid, "cgroup"))?;
        let mode = if Path::new("/run/systemd/system").is_dir() && unit_pid(&ctl).ok() == Some(pid)
        {
            ensure!(euid() == 0, "systemd 服务请使用 sudo 运行升级程序");
            service(&ctl, "is-active")?;
            Mode::Systemd(ctl)
        } else {
            ensure!(
                !cgroup
                    .split('/')
                    .any(|s| (s.trim_end().ends_with(".service")
                        && s.trim_end() != "ddns-upgrade.service")
                        || s.starts_with("docker-")
                        || s == "docker"
                        || s.starts_with("kubepods")
                        || s.starts_with("lxc.")),
                "该进程由其他服务或容器管理，未尝试接管"
            );
            ensure!(
                uid == euid(),
                "独立进程由 UID {uid} 运行，请用该账号运行升级程序"
            );
            Mode::Manual
        };
        let (cwd, args, env) = settings(pid)?;
        let config = config_path(&cwd, &args, &env)?;
        ensure!(image(&config)? != exe, "配置文件与程序指向相同文件");
        let ports = listeners(pid)?;
        let status = fs::read_to_string(proc_path(pid, "status"))?;
        let umask = status
            .lines()
            .find_map(|s| s.strip_prefix("Umask:"))
            .and_then(|s| u32::from_str_radix(s.trim(), 8).ok())
            .unwrap_or(0o077);
        let version = version(&bin, uid, procdir.gid())?;
        ensure!(old.alive(), "检查时进程发生变化，请重试");
        Ok(Self {
            bin,
            config,
            old,
            mode,
            version,
            ports,
            cwd,
            args,
            env,
            umask,
        })
    }
    pub fn verify_old(&self) -> Result<()> {
        ensure!(
            self.old.alive()
                && unique(self.old.exe)? == self.old.pid
                && image(&self.bin)? == self.old.exe,
            "原有程序或进程已发生变化"
        );
        if let Mode::Systemd(ctl) = &self.mode {
            ensure!(unit_pid(ctl)? == self.old.pid, "systemd 服务已变化");
        }
        ensure!(
            config_path(&self.cwd, &self.args, &self.env)? == self.config,
            "配置路径已变化"
        );
        Ok(())
    }

    pub fn launch(&self, log: &Path) -> Result<Running> {
        match &self.mode {
            Mode::Systemd(ctl) => {
                service(ctl, "restart")?;
                // Type=simple 服务可能先返回 PID，稍后才完成 exec。
                let expected = image(&self.bin)?;
                let until = Instant::now() + Duration::from_secs(6);
                while Instant::now() < until {
                    if let Ok(pid) = unit_pid(ctl)
                        && let Ok(proc) = Process::read(pid)
                        && proc.exe == expected
                    {
                        return Ok(Running { proc, child: None });
                    }
                    thread::sleep(Duration::from_millis(150));
                }
                bail!("未发现运行目标程序的 systemd 主进程")
            }
            Mode::Manual => {
                let out = OpenOptions::new()
                    .append(true)
                    .create(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(log)?;
                let mut command = Command::new(&self.bin);
                command
                    .args(&self.args)
                    .current_dir(&self.cwd)
                    .env_clear()
                    .envs(&self.env)
                    .stdin(Stdio::null())
                    .stdout(out.try_clone()?)
                    .stderr(out);
                let mask = self.umask;
                // fork 后、exec 前只调用异步信号安全函数。
                unsafe {
                    command.pre_exec(move || {
                        if libc::setsid() < 0 {
                            return Err(io::Error::last_os_error());
                        }
                        libc::umask(mask);
                        Ok(())
                    });
                }
                let mut child = command.spawn().context("无法启动独立进程")?;
                let proc = match Process::read(child.id()) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(e).context("启动后进程立即退出");
                    }
                };
                Ok(Running {
                    proc,
                    child: Some(child),
                })
            }
        }
    }
    pub fn stop_new(&self, child: Option<&mut Running>) -> Result<()> {
        match &self.mode {
            Mode::Systemd(ctl) => service(ctl, "stop"),
            Mode::Manual => {
                if let Some(run) = child {
                    run.proc.stop()?;
                    if let Some(c) = &mut run.child {
                        let _ = c.try_wait();
                    }
                }
                Ok(())
            }
        }
    }
    pub fn healthy(&self, proc: Process, exe: Image) -> Result<()> {
        ensure!(proc.exe == exe, "启动的程序与预期不符");
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(500));
            ensure!(proc.alive(), "新进程提前退出或已被重新拉起");
        }
        if let Mode::Systemd(ctl) = &self.mode {
            service(ctl, "is-active")?;
            ensure!(unit_pid(ctl)? == proc.pid, "systemd 主进程发生变化");
        }
        ensure!(unique(exe)? == proc.pid, "运行实例发生变化");
        let (cwd, args, env) = settings(proc.pid)?;
        ensure!(
            config_path(&cwd, &args, &env)? == self.config,
            "重启后的配置路径发生变化"
        );
        ensure!(
            self.ports == listeners(proc.pid)?,
            "重启后的 TCP 监听地址发生变化"
        );
        Ok(())
    }
}
pub struct Running {
    pub proc: Process,
    child: Option<Child>,
}
