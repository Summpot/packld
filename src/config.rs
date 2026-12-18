use crate::codec::encoder::Effort;
use anyhow::{Context, Result, bail, ensure};
use std::{env, ffi::OsString, str::FromStr};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flavor {
    Cc,
    Ld,
    Msvc,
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

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LazyCode {
    #[default]
    Off,
    On,
    Prefetch,
}

impl LazyCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Prefetch => "prefetch",
        }
    }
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
    Off,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub real: Option<OsString>,
    pub flavor: Option<Flavor>,
    pub code: Code,
    pub lazy_code: LazyCode,
    pub startup: Startup,
    pub bcj: Bcj,
    pub shuffle: bool,
    pub data: Data,
    pub debug: DebugFormat,
    pub min_bytes: Option<usize>,
    pub effort: Effort,
    pub jobs: usize,
    pub decode_jobs: usize,
    pub code_prefix: usize,
    pub deterministic: bool,
    pub trace: bool,
    pub disabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Startup {
    pub profile: Option<OsString>,
    pub hot_bytes: Option<usize>,
    pub prefetch_bytes: Option<usize>,
    pub record: bool,
}

fn budget(key: &str) -> Result<Option<usize>> {
    let s = value(key, "")?;
    if s.is_empty() {
        return Ok(None);
    }
    let (digits, scale) = match s.as_bytes().last() {
        Some(b'k' | b'K') => (&s[..s.len() - 1], 1024),
        Some(b'm' | b'M') => (&s[..s.len() - 1], 1024 * 1024),
        _ => (s.as_str(), 1),
    };
    let bytes = digits
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .with_context(|| {
            format!("{key} expects bytes or an integer with K or M suffix, got {s:?}")
        })?;
    Ok(Some(bytes))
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
                code: Code::Off,
                lazy_code: LazyCode::Off,
                startup: Startup::default(),
                bcj: Bcj::Off,
                shuffle: false,
                data: Data::Off,
                debug: DebugFormat::Off,
                min_bytes: None,
                effort: Effort::default(),
                jobs: 1,
                decode_jobs: 1,
                code_prefix: 0,
                deterministic: false,
            });
        }
        let algorithm = value("PACKLD_ALGORITHM", "plz")?;
        ensure!(
            algorithm == "plz",
            "PACKLD_ALGORITHM expects plz, got {algorithm:?}"
        );
        let code = match value("PACKLD_CODE", "auto")?.as_str() {
            "auto" => Code::Auto,
            "off" => Code::Off,
            _ => bail!("PACKLD_CODE expects auto or off"),
        };
        let lazy_code = match value("PACKLD_LAZY_CODE", "off")?.as_str() {
            "off" => LazyCode::Off,
            "on" => LazyCode::On,
            "prefetch" => LazyCode::Prefetch,
            _ => bail!("PACKLD_LAZY_CODE expects off, on or prefetch"),
        };
        let startup = Startup {
            profile: env::var_os("PACKLD_STARTUP_PROFILE").filter(|v| !v.is_empty()),
            hot_bytes: budget("PACKLD_HOT_EAGER")?,
            prefetch_bytes: budget("PACKLD_PREFETCH_BUDGET")?,
            record: flag("PACKLD_RECORD_PROFILE", false)?,
        };
        ensure!(
            !startup.record
                || (lazy_code == LazyCode::On
                    && startup.profile.is_none()
                    && startup.hot_bytes.is_none()
                    && startup.prefetch_bytes.is_none()),
            "PACKLD_RECORD_PROFILE requires PACKLD_LAZY_CODE=on without a profile or budgets"
        );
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
            "off" => DebugFormat::Off,
            _ => bail!("PACKLD_DEBUG expects auto, zlib or off"),
        };
        let effort = match value("PACKLD_EFFORT", "balanced")?.as_str() {
            "fast" => Effort::Fast,
            "balanced" => Effort::Balanced,
            "max" => Effort::Max,
            _ => bail!("PACKLD_EFFORT expects fast, balanced or max"),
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
            code,
            lazy_code,
            startup,
            bcj,
            shuffle: flag("PACKLD_SHUFFLE", true)?,
            data,
            debug,
            min_bytes,
            effort,
            jobs,
            decode_jobs,
            code_prefix,
            deterministic,
            trace,
            disabled,
        })
    }
}
