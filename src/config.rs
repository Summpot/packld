use anyhow::{Context, Result, bail, ensure};
use std::{env, ffi::OsString, str::FromStr};

pub const DEFAULT_ZSTD_LEVEL: i32 = 9;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flavor {
    Cc,
    Ld,
    Msvc,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Codec {
    Zstd(i32),
    Misa77(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Data {
    Auto,
    Marked,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Code {
    Auto,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bcj {
    Auto,
    On,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DebugFormat {
    Auto,
    Zlib,
    Zstd,
    Off,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub real: Option<OsString>,
    pub flavor: Option<Flavor>,
    pub codec: Codec,
    pub code: Code,
    pub bcj: Bcj,
    pub shuffle: bool,
    pub data: Data,
    pub debug: DebugFormat,
    pub min_bytes: Option<usize>,
    pub jobs: usize,
    pub decode_jobs: usize,
    pub code_prefix: usize,
    pub deterministic: bool,
    pub trace: bool,
    pub disabled: bool,
}

fn value(key: &str, default: &str) -> Result<String> {
    match env::var(key) {
        Ok(s) => Ok(s),
        Err(env::VarError::NotPresent) => Ok(default.to_string()),
        Err(e) => Err(e).context(key.to_string()),
    }
}

fn optional_number<T: FromStr>(key: &str) -> Result<Option<T>> {
    let s = value(key, "")?;
    if s.is_empty() {
        return Ok(None);
    }
    s.parse()
        .map(Some)
        .map_err(|_| anyhow::anyhow!("{key} must be an integer, got {s:?}"))
}

fn number<T: FromStr>(key: &str, default: T) -> Result<T> {
    Ok(optional_number(key)?.unwrap_or(default))
}

fn flag(key: &str, default: bool) -> Result<bool> {
    match value(key, if default { "1" } else { "0" })?.as_str() {
        "1" | "yes" | "true" => Ok(true),
        "0" | "no" | "false" => Ok(false),
        s => bail!("{key} expects 0 or 1, got {s:?}"),
    }
}

impl Codec {
    pub fn new(name: &str, level: i32) -> Result<Self> {
        match name {
            "zstd" => {
                ensure!(
                    (-7..=22).contains(&level),
                    "PACKLD_LEVEL for zstd must be -7..=22"
                );
                Ok(Self::Zstd(level))
            }
            "misa77" => {
                ensure!(
                    (1..=5).contains(&level),
                    "PACKLD_LEVEL for misa77 Light must be 1..=5"
                );
                Ok(Self::Misa77(level as u8))
            }
            _ => bail!("PACKLD_ALGORITHM expects zstd or misa77, got {name:?}"),
        }
    }
}

impl Config {
    pub fn read() -> Result<Self> {
        let flavor = match value("PACKLD_FLAVOR", "auto")?.as_str() {
            "auto" => None,
            "cc" => Some(Flavor::Cc),
            "ld" => Some(Flavor::Ld),
            "msvc" => Some(Flavor::Msvc),
            _ => bail!("PACKLD_FLAVOR expects auto, cc, ld or msvc"),
        };
        let real = env::var_os("PACKLD_REAL_LINKER").filter(|v| !v.is_empty());
        let disabled = flag("PACKLD_DISABLE", false)?;
        let trace = flag("PACKLD_TRACE", false)?;
        if disabled {
            return Ok(Self {
                real,
                flavor,
                disabled,
                trace,
                codec: Codec::Zstd(DEFAULT_ZSTD_LEVEL),
                code: Code::Off,
                bcj: Bcj::Off,
                shuffle: false,
                data: Data::Off,
                debug: DebugFormat::Off,
                min_bytes: None,
                jobs: 1,
                decode_jobs: 1,
                code_prefix: 0,
                deterministic: false,
            });
        }
        let algorithm = value("PACKLD_ALGORITHM", "zstd")?;
        let level = if algorithm == "zstd" {
            DEFAULT_ZSTD_LEVEL
        } else {
            1
        };
        let codec = Codec::new(&algorithm, number("PACKLD_LEVEL", level)?)?;
        let code = match value("PACKLD_CODE", "auto")?.as_str() {
            "auto" => Code::Auto,
            "off" => Code::Off,
            _ => bail!("PACKLD_CODE expects auto or off"),
        };
        let bcj = match value("PACKLD_BCJ", "auto")?.as_str() {
            "auto" => Bcj::Auto,
            "on" => Bcj::On,
            "off" => Bcj::Off,
            _ => bail!("PACKLD_BCJ expects auto, on or off"),
        };
        let data = match value("PACKLD_DATA", "auto")?.as_str() {
            "auto" => Data::Auto,
            "marked" => Data::Marked,
            "off" => Data::Off,
            _ => bail!("PACKLD_DATA expects auto, marked or off"),
        };
        let debug = match value("PACKLD_DEBUG", "auto")?.as_str() {
            "auto" => DebugFormat::Auto,
            "zlib" => DebugFormat::Zlib,
            "zstd" => DebugFormat::Zstd,
            "off" => DebugFormat::Off,
            _ => bail!("PACKLD_DEBUG expects auto, zlib, zstd or off"),
        };
        let jobs = number(
            "PACKLD_JOBS",
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(8),
        )?;
        ensure!((1..=256).contains(&jobs), "PACKLD_JOBS must be 1..=256");
        // This cap is baked into the executable. Never derive it from the build host.
        let decode_jobs = match value("PACKLD_DECODE_JOBS", "auto")?.as_str() {
            "auto" => 8,
            s => s
                .parse::<usize>()
                .ok()
                .filter(|v| (1..=8).contains(v))
                .context("PACKLD_DECODE_JOBS expects auto or 1..=8")?,
        };
        let code_prefix = number("PACKLD_CODE_PREFIX", 0)?;
        let min_bytes = optional_number("PACKLD_MIN_BYTES")?;
        ensure!(
            min_bytes.is_none_or(|n| n >= 4096),
            "PACKLD_MIN_BYTES must be at least 4096"
        );
        let deterministic = flag("PACKLD_DETERMINISTIC", true)?;
        Ok(Self {
            real,
            flavor,
            codec,
            code,
            bcj,
            shuffle: flag("PACKLD_SHUFFLE", true)?,
            data,
            debug,
            min_bytes,
            jobs,
            decode_jobs,
            code_prefix,
            deterministic,
            trace,
            disabled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_codecs_and_unsupported_levels() {
        assert!(Codec::new("other", 1).is_err());
        for (name, lo, hi) in [("misa77", 1, 5), ("zstd", -7, 22)] {
            assert!(Codec::new(name, lo - 1).is_err());
            assert!(Codec::new(name, hi + 1).is_err());
            assert!(Codec::new(name, lo).is_ok());
            assert!(Codec::new(name, hi).is_ok());
        }
    }
}
