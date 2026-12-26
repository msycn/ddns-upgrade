use anyhow::{Result, ensure};
use std::{fmt, str::FromStr};
#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Debug)]
pub struct Version(pub u32, pub u32, pub u32);

impl FromStr for Version {
    type Err = anyhow::Error;
    fn from_str(input: &str) -> Result<Self> {
        let s = input.trim();
        let parts: Vec<_> = s.strip_prefix('v').unwrap_or(s).split('.').collect();
        ensure!(
            parts.len() == 3
                && parts.iter().all(|p| !p.is_empty()
                    && p.len() <= 6
                    && p.bytes().all(|b| b.is_ascii_digit())
                    && (p.len() == 1 || !p.starts_with('0'))),
            "请输入三段数字版本号，例如 6.18.5 或 v6.18.5"
        );
        Ok(Self(
            parts[0].parse()?,
            parts[1].parse()?,
            parts[2].parse()?,
        ))
    }
}
impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts() {
        for s in ["6.18.5", "v6.18.5", " 6.18.5\n"] {
            assert_eq!(s.parse::<Version>().unwrap().to_string(), "6.18.5");
        }
    }
    #[test]
    fn rejects() {
        for s in [
            "",
            "v",
            "vv6.18.5",
            "latest",
            "\n",
            "06.1.1",
            "6.18.5.1",
            "6.18",
            "6.18.5/x",
            "6.18.5;id",
            "6.18.5-rc.1",
            "6.18.５",
            "6.-1.12",
        ] {
            assert!(s.parse::<Version>().is_err(), "{s}");
        }
    }
    #[test]
    fn order() {
        assert!("6.18.10".parse::<Version>().unwrap() > Version(6, 18, 9));
    }
}
