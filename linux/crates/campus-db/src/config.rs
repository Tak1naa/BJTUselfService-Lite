use crate::{paths, storage};
use campus_core::{Error, Result};
use std::{collections::BTreeMap, io::Write, path::Path};
#[derive(Default)]
pub struct Config {
    pub values: BTreeMap<String, String>,
}
const KEYS: &[&str] = &[
    "auto_refresh",
    "vault.backend",
    "network.proxy",
    "rooms.live",
    "homework.legacy_http",
    "courseware.legacy_http",
    "endpoints.mis",
    "endpoints.sso",
    "endpoints.aa",
    "endpoints.calendar",
    "endpoints.smart",
    "endpoints.headcount",
    "endpoints.phyvlab",
    "endpoints.mail",
    "endpoints.xshdzx",
    "grades.fresh_seconds",
    "update.check",
];
impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let data = std::fs::read_to_string(path).map_err(storage)?;
        let mut values = BTreeMap::new();
        for (line_no, line) in data
            .lines()
            .enumerate()
            .map(|(i, s)| (i + 1, s.trim()))
            .filter(|(_, s)| !s.is_empty() && !s.starts_with('#'))
        {
            let (k, v) = line.split_once('=').ok_or_else(|| {
                Error::Usage(format!("config line {line_no} must contain key = value"))
            })?;
            let (k, v) = (k.trim(), v.trim());
            if !KEYS.contains(&k) {
                eprintln!("campus: ignoring unknown config key `{k}` on line {line_no}");
                continue;
            }
            Self::validate(k, v)?;
            values.insert(k.into(), v.into());
        }
        Ok(Self { values })
    }
    pub fn get(&self, key: &str) -> Option<String> {
        let env = format!("CAMPUS_PORTAL_{}", key.replace('.', "_").to_uppercase());
        std::env::var(env)
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| self.values.get(key).cloned())
    }
    pub fn validate(k: &str, v: &str) -> Result<()> {
        if !KEYS.contains(&k) || v.contains(['\n', '\r', '\0']) {
            return Err(Error::Usage("unknown or unsafe config setting".into()));
        }
        match k {
            "vault.backend" if !["keyring", "file", "passphrase"].contains(&v) => Err(
                Error::Usage("vault.backend: keyring|file|passphrase".into()),
            ),
            "network.proxy" if !["direct", "system"].contains(&v) => {
                Err(Error::Usage("network.proxy: direct|system".into()))
            }
            "auto_refresh" if !["off", "background", "foreground"].contains(&v) => Err(
                Error::Usage("auto_refresh: off|background|foreground".into()),
            ),
            "rooms.live" | "homework.legacy_http" | "courseware.legacy_http" | "update.check"
                if !["on", "off"].contains(&v) =>
            {
                Err(Error::Usage(format!("{k}: on|off")))
            }
            "grades.fresh_seconds" => {
                let seconds: i64 = v
                    .parse()
                    .map_err(|_| Error::Usage("grades.fresh_seconds: 1..2592000".into()))?;
                if !(1..=2_592_000).contains(&seconds) {
                    return Err(Error::Usage("grades.fresh_seconds: 1..2592000".into()));
                }
                Ok(())
            }
            k if k.starts_with("endpoints.") => {
                campus_core::validate_endpoint_url(k, v)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }
    pub fn set(&mut self, path: &Path, key: &str, value: Option<&str>) -> Result<()> {
        if let Some(v) = value {
            Self::validate(key, v)?;
            self.values.insert(key.into(), v.into());
        } else {
            self.values.remove(key);
        }
        paths::private_dir(path.parent().ok_or_else(|| storage("config parent"))?)?;
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        let mut f = paths::private_file(&tmp)?;
        f.set_len(0).map_err(storage)?;
        for (k, v) in &self.values {
            writeln!(f, "{k} = {v}").map_err(storage)?;
        }
        f.sync_all().map_err(storage)?;
        std::fs::rename(tmp, path).map_err(storage)
    }
}
