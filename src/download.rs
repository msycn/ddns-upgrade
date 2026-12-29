use anyhow::{Context, Result, ensure};
use std::time::Duration;
use ureq::{
    Agent,
    tls::{Certificate, RootCerts, TlsConfig},
};
const ROOT: &str = "https://github.com/jeessy2/ddns-go/releases/download";
fn agent() -> Result<Agent> {
    let native = rustls_native_certs::load_native_certs();
    let roots = if native.certs.is_empty() {
        RootCerts::WebPki
    } else {
        RootCerts::from(
            native
                .certs
                .into_iter()
                .map(|c| Certificate::from_der(c.as_ref()).to_owned()),
        )
    };
    let tls = TlsConfig::builder()
        .root_certs(roots)
        .unversioned_rustls_crypto_provider(
            rustls::ClientConfig::builder().crypto_provider().clone(),
        )
        .build();
    // HTTPS 专用代理优先于通用的 ALL_PROXY。代理地址不进入日志。
    let proxy = match std::env::var("https_proxy").or_else(|_| std::env::var("HTTPS_PROXY")) {
        Ok(p) if !p.is_empty() => {
            Some(ureq::Proxy::new(&p).map_err(|_| anyhow::anyhow!("HTTPS 代理配置无效"))?)
        }
        _ => ureq::Proxy::try_from_env(),
    };
    Ok(Agent::config_builder()
        .proxy(proxy)
        .https_only(true)
        .max_redirects(6)
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(120)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .user_agent("ddns-upgrade/1.1")
        .build()
        .into())
}
fn get(client: &Agent, version: &str, file: &str, limit: u64) -> Result<Vec<u8>> {
    let url = format!("{ROOT}/v{version}/{file}");
    let mut response = client
        .get(&url)
        .call()
        .with_context(|| format!("无法从 GitHub 获取 {file}，请检查目标版本和网络"))?;
    ensure!(
        response.status().as_u16() == 200,
        "服务器未返回完整文件 {file}"
    );
    Ok(response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()?)
}

use crate::Version;
use anyhow::bail;
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};
use tar::Archive;

const MIB: u64 = 1024 * 1024;
const SHA_6185: &str = "60e002fa7ec71b69d6dbb051b6924aba14f4acb76b181040d8f87428bf3fb415";

fn checksum(data: &[u8], file: &str) -> Result<String> {
    let mut found = None;
    for line in std::str::from_utf8(data)?.lines() {
        let parts: Vec<_> = line.split_ascii_whitespace().collect();
        if parts.len() != 2 || parts[1].strip_prefix('*').unwrap_or(parts[1]) != file {
            continue;
        }
        ensure!(found.is_none(), "校验清单中存在重复记录");
        ensure!(
            parts[0].len() == 64 && parts[0].bytes().all(|b| b.is_ascii_hexdigit()),
            "无效的 SHA-256 校验值"
        );
        found = Some(parts[0].to_ascii_lowercase());
    }
    found.context("官方校验清单缺少指定的 Linux x86_64 安装包")
}

pub fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn extract(pkg: &[u8]) -> Result<Vec<u8>> {
    let mut ar = Archive::new(GzDecoder::new(pkg).take(128 * MIB));
    let mut out = None;
    for entry in ar.entries()? {
        let mut e = entry?;
        let name = e.path_bytes();
        if name.as_ref() != b"ddns-go" && name.as_ref() != b"./ddns-go" {
            continue;
        }
        ensure!(
            out.is_none() && e.header().entry_type().is_file() && e.size() <= 64 * MIB,
            "安装包中的 ddns-go 文件异常"
        );
        let mut buf = Vec::new();
        e.read_to_end(&mut buf)?;
        ensure!(
            buf.len() as u64 == e.size()
                && buf.starts_with(b"\x7fELF\x02\x01")
                && buf.get(18..20) == Some(&[62, 0]),
            "安装包中的程序不是有效的 Linux x86_64 可执行文件"
        );
        out = Some(buf);
    }
    out.context("安装包中没有 ddns-go")
}

fn fetch(a: &Agent, v: &str, file: &str, max: u64, cancel: &AtomicBool) -> Result<Vec<u8>> {
    for i in 0..3 {
        ensure!(!cancel.load(Ordering::Relaxed), "操作已取消");
        match get(a, v, file, max) {
            Ok(value) => return Ok(value),
            Err(e) => {
                if let Some(ureq::Error::StatusCode(404)) = e.downcast_ref::<ureq::Error>() {
                    bail!("GitHub 未找到 v{v} 对应的 {file}，请确认版本号");
                }
                if i == 2 {
                    return Err(e);
                }
                eprintln!("下载 {file} 未成功，将自动重试。");
                thread::sleep(Duration::from_secs(1 + i));
            }
        }
    }
    unreachable!()
}

pub fn package(ver: Version, cancel: &AtomicBool) -> Result<Vec<u8>> {
    let v = ver.to_string();
    let file = format!("ddns-go_{v}_linux_x86_64.tar.gz");
    let a = agent()?;
    let sums = fetch(&a, &v, "checksums.txt", 512 * 1024, cancel)?;
    let expected = checksum(&sums, &file)?;
    if v == "6.18.5" {
        ensure!(
            expected == SHA_6185,
            "官方清单与已核实的 v6.18.5 校验值不一致"
        );
    }
    let pkg = fetch(&a, &v, &file, 48 * MIB, cancel)?;
    ensure!(
        digest(&pkg) == expected,
        "下载文件的 SHA-256 与官方清单不一致"
    );
    extract(&pkg)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_asset() {
        let s = format!("{SHA_6185}  other\n{SHA_6185}  *wanted\r\n");
        assert_eq!(checksum(s.as_bytes(), "wanted").unwrap(), SHA_6185);
        assert!(checksum(s.as_bytes(), "want").is_err());
        assert!(checksum(format!("{s}{s}").as_bytes(), "wanted").is_err());
        assert!(checksum(b"abcd  wanted", "wanted").is_err());
    }
    #[test]
    fn invalid_archive() {
        assert!(extract(b"not a tarball").is_err());
    }
}

fn tag(url: &str) -> Result<crate::Version> {
    let v = url
        .strip_prefix("https://github.com/jeessy2/ddns-go/releases/tag/v")
        .context("最新版本链接不符合预期")?;
    let n: crate::Version = v.parse()?;
    ensure!(n.to_string() == v, "正式版本号无效");
    Ok(n)
}
pub fn latest() -> Result<crate::Version> {
    let r = agent()?
        .get("https://github.com/jeessy2/ddns-go/releases/latest")
        .config()
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build()
        .call()
        .context("GitHub 最新版本查询失败")?;
    ensure!(r.status().is_redirection(), "没有收到正式版跳转");
    tag(r
        .headers()
        .get("location")
        .context("缺少版本链接")?
        .to_str()?)
}
#[test]
fn stable_release() {
    let base = "https://github.com/jeessy2/ddns-go/releases/tag/v";
    assert_eq!(
        tag(&format!("{base}6.18.5")).unwrap(),
        crate::Version(6, 18, 5)
    );
    assert!(tag(&format!("{base}7.0.0-rc1")).is_err());
    assert!(tag("https://example.com/v6.18.5").is_err());
}
