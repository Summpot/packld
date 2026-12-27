use crate::{
    args::{self, Input, Plan},
    codec::encoder,
    config::{Code, Config, Data, Flavor},
    image,
    pack::{self, Stats},
    response,
    temp::TempDir,
};
use anyhow::{Context, Result, ensure};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufWriter, Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::OnceLock,
    time::Instant,
};

mod aot;
mod backend;
mod mold;
#[cfg(windows)]
mod msvc;

fn linker_arg(flavor: Flavor, option: &str) -> OsString {
    if flavor == Flavor::Cc {
        format!("-Wl,{option}").into()
    } else {
        option.into()
    }
}

fn options(args: &mut Vec<OsString>, config: &Config, plan: &Plan, stats: &Stats, zig: bool) {
    let mut extra = Vec::new();
    for name in &stats.keep {
        if zig {
            extra.push(linker_arg(plan.flavor, &format!("-u,{name}")));
        } else {
            extra.push(linker_arg(plan.flavor, &format!("--undefined={name}")));
        }
    }
    // AArch64 BFD can place read-only data after .text in a combined
    // executable load. The preinitializer needs that data before startup.
    if plan.policy.native_aot
        && plan.arm
        && !plan.mingw
        && !zig
        && plan.flavor == Flavor::Cc
        && config.code != Code::Off
        && !args.iter().filter_map(|s| s.to_str()).any(|s| {
            s.split(',').any(|v| {
                matches!(
                    v,
                    "separate-code" | "noseparate-code" | "-zseparate-code" | "-znoseparate-code"
                )
            })
        })
    {
        extra.push(linker_arg(plan.flavor, "-z,separate-code"));
    }
    if plan.mingw && plan.policy.shared && zig {
        // cargo-zigbuild discards rustc's -Wl,.../list.def. Zig accepts
        // the file as a positional input and honors the exact export list.
        for arg in args.iter_mut() {
            if let Some(path) = arg.to_str().and_then(|s| s.strip_prefix("-Wl,"))
                && Path::new(path).file_name() == Some(OsStr::new("list.def"))
                && Path::new(path).is_file()
            {
                *arg = path.into();
            }
        }
    } else if plan.mingw && plan.policy.shared && stats.assets > 0 {
        let mut hidden = vec!["packld_decode_v1", "pk_plz_decode"];
        hidden.extend(stats.keep.iter().map(String::as_str));
        for name in hidden {
            extra.push(linker_arg(
                plan.flavor,
                &format!("--exclude-symbols={name}"),
            ));
        }
    }
    if config.deterministic {
        if plan.flavor == Flavor::Msvc {
            let has = |option: &str| {
                args.iter()
                    .filter_map(|s| s.to_str())
                    .filter_map(|s| s.strip_prefix(['/', '-']))
                    .any(|s| {
                        s.split(':')
                            .next()
                            .is_some_and(|key| key.eq_ignore_ascii_case(option))
                    })
            };
            if !has("brepro") && !has("brepro-") && !has("timestamp") {
                extra.push(OsString::from("/Brepro"));
            }
            if !has("incremental") {
                extra.push(OsString::from("/INCREMENTAL:NO"));
            }
            if !has("pdbaltpath") && has("debug") {
                extra.push(OsString::from("/PDBALTPATH:%_PDB%"));
            }
        } else if plan.mingw
            && !zig
            && !args
                .iter()
                .any(|a| a.to_string_lossy().contains("insert-timestamp"))
        {
            extra.push(linker_arg(plan.flavor, "--no-insert-timestamp"));
        }
    }
    args.extend(extra);
}

struct Prepared {
    replacement: Option<OsString>,
    stats: Stats,
    bitcode: bool,
    target: Option<pack::Target>,
}

struct Staging<'a> {
    output: &'a Path,
    dir: OnceLock<Result<TempDir>>,
}

impl Staging<'_> {
    fn path(&self) -> Result<&Path> {
        self.dir
            .get_or_init(|| workspace(self.output))
            .as_ref()
            .map(TempDir::path)
            .map_err(|err| anyhow::anyhow!("{err:#}"))
    }
}

fn prepare(
    scope: &mut encoder::Scope<'_>,
    input: &Input,
    plan: &Plan,
    config: &Config,
    staging: &Staging<'_>,
) -> Result<Prepared> {
    let path = &input.path;
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let stable_path = config.deterministic && plan.flavor == Flavor::Msvc && rustc_temporary(path);
    let mut skip = plan.policy.data == Data::Off || len < plan.policy.min_bytes as u64;
    let policy = pack::Policy {
        input_index: input.index,
        ..plan.policy
    };
    if (skip && !stable_path) || len >= 8 * 1024 * 1024 {
        let mut magic = [0; pack::PROBE_BYTES];
        let count = usize::try_from(len.min(magic.len() as u64))?;
        let bytes = &mut magic[..count];
        file.read_exact(bytes)?;
        let archive = bytes.starts_with(b"!<arch>\n");
        if archive && !skip {
            let result =
                pack::archive::transform(scope, &object::read::ReadCache::new(&mut file), &policy)?;
            return stage_archive(staging, input, file, result, stable_path);
        }
        if !bytes.starts_with(b"!<thin>\n")
            && (skip
                || !pack::possible(
                    &object::read::ReadCache::new(&mut file),
                    0,
                    usize::try_from(len)?,
                    bytes,
                    &policy,
                ))
        {
            let bitcode = if archive {
                pack::contains_bitcode(&object::read::ReadCache::new(&mut file))
            } else {
                pack::is_bitcode(bytes)
            };
            let replacement = if stable_path {
                file.rewind()?;
                Some(stage_input(staging.path()?, input, |out| {
                    io::copy(&mut file, out).map(|_| ())
                })?)
            } else {
                None
            };
            return Ok(Prepared {
                replacement,
                stats: Stats::default(),
                bitcode,
                target: pack::Target::detect(bytes),
            });
        }
        file.rewind()?;
    }
    let mut buf = Vec::new();
    buf.try_reserve_exact(usize::try_from(len)?)?;
    file.read_to_end(&mut buf)?;
    let thin = buf.starts_with(b"!<thin>\n");
    if thin
        && plan.policy.data != Data::Off
        && let Some(archive) = pack::materialize_thin(&buf, path)?
    {
        buf = archive;
        skip = false;
    }
    if !skip && buf.starts_with(b"!<arch>\n") {
        let archive = pack::archive::transform(scope, buf.as_slice(), &policy)?;
        return stage_archive(
            staging,
            input,
            Cursor::new(&buf),
            archive,
            stable_path && !thin,
        );
    }
    let mut result = Prepared {
        bitcode: pack::contains_bitcode(buf.as_slice()),
        target: pack::Target::detect(&buf),
        replacement: None,
        stats: Stats::default(),
    };
    // Flush each transformed input on its own worker. A large link should not
    // have to retain every rewritten archive in memory until the last finishes.
    if !skip && let Some(change) = pack::object(scope, &buf, &policy)? {
        result.stats = change.stats;
        result.replacement = Some(stage_input(staging.path()?, input, |out| {
            out.write_all(&change.bytes)
        })?);
    } else if stable_path && !thin {
        result.replacement = Some(stage_input(staging.path()?, input, |out| {
            out.write_all(&buf)
        })?);
    }
    Ok(result)
}

fn path_hash(bytes: &[u8]) -> u128 {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    hash
}

fn workspace(output: &Path) -> Result<TempDir> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let hash = format!("{:032x}", path_hash(output.as_os_str().as_encoded_bytes()));
    let name = format!(".packld-{}", &hash[..20]);
    // PDBs and LTO may record absolute input paths. Reserve a stable path
    // atomically. Never share, trust or remove a pre-existing directory.
    match TempDir::create_in(parent, &name) {
        Ok(dir) => Ok(dir),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            TempDir::create_unique_in(parent, &name).map_err(Into::into)
        }
        Err(err) => {
            Err(err).with_context(|| format!("creating staging directory in {}", parent.display()))
        }
    }
}

fn stage_archive(
    staging: &Staging<'_>,
    input: &Input,
    source: impl Read + Seek,
    archive: pack::archive::Output,
    stable_path: bool,
) -> Result<Prepared> {
    let replacement = if archive.stats.members > 0 || stable_path {
        Some(stage_input(staging.path()?, input, |file| {
            let mut out = BufWriter::with_capacity(256 * 1024, file);
            archive.write_to(source, &mut out)?;
            out.flush()
        })?)
    } else {
        None
    };
    Ok(Prepared {
        replacement,
        stats: archive.stats,
        bitcode: archive.bitcode,
        target: None,
    })
}

fn stage_input(
    dir: &Path,
    input: &Input,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> Result<OsString> {
    let folder = dir.join(input.index.to_string());
    fs::create_dir(&folder)?;
    let path = folder.join(input.path.file_name().context("input has no filename")?);
    write(&mut fs::File::create(&path)?)?;
    let mut value = OsString::from(&input.prefix);
    value.push(path);
    Ok(value)
}

// MSVC reuses a PDB even with /INCREMENTAL:NO and /Brepro. Its incremented
// CodeView age becomes part of the PE. Link into a fresh database of the same
// basename and publish it intact, only after a successful link.
struct DebugDatabase {
    _dir: TempDir,
    staged: PathBuf,
    output: PathBuf,
}

impl DebugDatabase {
    fn prepare(args: &mut Vec<OsString>, plan: &Plan) -> Result<Option<Self>> {
        let mut enabled = false;
        let mut pdb = None;
        for (i, arg) in args.iter().enumerate() {
            let Some(opt) = arg.to_str().and_then(|s| s.strip_prefix(['/', '-'])) else {
                continue;
            };
            let key = opt.to_ascii_lowercase();
            if key == "debug" || key.starts_with("debug:") {
                enabled = key != "debug:none";
            }
            if matches!(
                key.as_str(),
                "incremental" | "incremental:yes" | "debug:fastlink"
            ) {
                return Ok(None);
            }
            if key.starts_with("pdb:") {
                if key == "pdb:none" {
                    return Ok(None);
                }
                pdb = Some((i, PathBuf::from(&opt[4..])));
            }
        }
        if !enabled {
            return Ok(None);
        }
        let (i, output) = pdb.unwrap_or_else(|| (args.len(), plan.output.with_extension("pdb")));
        let dir = workspace(&output)?;
        let staged = dir
            .path()
            .join(output.file_name().context("missing PDB name")?);
        let mut flag = OsString::from("/PDB:");
        flag.push(&staged);
        if i == args.len() {
            args.push(flag);
        } else {
            args[i] = flag;
        }
        Ok(Some(Self {
            _dir: dir,
            staged,
            output,
        }))
    }

    fn publish(self) -> Result<()> {
        if self.staged.is_file() {
            fs::rename(&self.staged, &self.output)
                .with_context(|| format!("publishing {}", self.output.display()))?;
        }
        Ok(())
    }
}

fn rustc_temporary(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str)
        .is_some_and(|dir| dir.len() == 11 && dir.starts_with("rustc"))
}

fn runtime(
    dir: &Path,
    plan: &Plan,
    target: pack::Target,
    kind: pack::Runtime,
) -> Result<Vec<OsString>> {
    ensure!(
        target.windows() == (plan.mingw || plan.flavor == Flavor::Msvc),
        "linker and input formats disagree. Check PACKLD_FLAVOR and the target toolchain"
    );
    let units = target.runtime(kind);
    let mut out = vec![];
    if kind == pack::Runtime::NativeAotLibrary {
        out.push(linker_arg(plan.flavor, "-init=packld_aot_init"));
    }
    for (name, unit) in ["packld-init.o", "packld-decode.o"].into_iter().zip(units) {
        let path = dir.join(name);
        fs::write(&path, unit)?;
        out.push(path.into_os_string());
    }
    Ok(out)
}

pub fn run(argv0: OsString, mut original: Vec<OsString>) -> Result<ExitStatus> {
    let start = Instant::now();
    let mut config = Config::read()?;
    ensure!(
        env::var_os("_PACKLD_ACTIVE").is_none(),
        "recursive linker invocation. Set PACKLD_REAL_LINKER to a native linker or driver"
    );
    let aot_zig = match aot::invocation(&argv0, &mut original)? {
        aot::Invocation::Default => None,
        aot::Invocation::Forward(mut cmd) => {
            return cmd
                .env("_PACKLD_ACTIVE", "1")
                .status()
                .context("running AotAnywhere's Zig driver");
        }
        aot::Invocation::Link(cmd, flavor) => {
            config.flavor = Some(flavor);
            Some(cmd)
        }
    };
    let guess = args::infer(&argv0, &original, &config);
    let mut args = if config.disabled
        && !original.iter().any(|arg| {
            arg.to_str()
                .is_some_and(|s| s.starts_with('@') && s.ends_with("linker-arguments"))
        }) {
        original.clone()
    } else {
        response::expand(&original, guess == Flavor::Msvc)?
    };
    let flavor = args::infer(&argv0, &args, &config);
    if flavor == Flavor::Cc && !config.disabled {
        args = args::expand_linker_lists(args);
    }
    let mut plan = Plan::parse_link(&args, flavor, &config, aot_zig.is_some());
    let rust_linker = backend::rust_linker(&mut plan, &config, &mut args);
    let converted = plan.flavor != flavor;
    let flavor = plan.flavor;
    let mut stats = Stats::default();
    let mut bitcode = false;
    let staging = Staging {
        output: &plan.output,
        dir: OnceLock::new(),
    };
    let mut pdb = None;
    if !config.disabled && !plan.query {
        if !plan.inputs.is_empty() {
            let pool = encoder::pool(config.jobs, config.trace);
            let mut scope = pool.scope();
            let prepared = encoder::par_map(&mut scope, &plan.inputs, &|scope, input| {
                prepare(scope, input, &plan, &config, &staging)
                    .with_context(|| format!("preparing {}", input.path.display()))
            })
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
            let detected = prepared.iter().find_map(|p| p.target);
            let mut redundant_names = Vec::new();
            for (input, prepared) in plan.inputs.iter().zip(prepared) {
                bitcode |= prepared.bitcode;
                if let Some(replacement) = prepared.replacement {
                    stats.merge(prepared.stats)?;
                    args[input.index] = replacement;
                    if input.separate_name {
                        redundant_names.push(input.index + 1);
                    }
                }
            }
            for index in redundant_names.into_iter().rev() {
                args.remove(index);
            }
            if let Some(target) = stats.target.or(detected) {
                plan.arm = target.arm();
                if plan.flavor != Flavor::Msvc {
                    plan.mingw = target.windows();
                }
            }
            let kind = if !plan.policy.shared {
                pack::Runtime::Executable
            } else if plan.policy.native_aot
                && flavor == Flavor::Cc
                && !plan.mingw
                && config.code != Code::Off
                && detected.is_some()
            {
                if aot_zig.is_some() {
                    pack::Runtime::ZigAotLibrary
                } else {
                    pack::Runtime::NativeAotLibrary
                }
            } else {
                pack::Runtime::Shared
            };
            if stats.assets > 0
                || matches!(
                    kind,
                    pack::Runtime::NativeAotLibrary | pack::Runtime::ZigAotLibrary
                )
            {
                let target = stats
                    .target
                    .or(detected)
                    .context("missing runtime target")?;
                let dir = staging.path()?;
                if plan.implicit_output {
                    let mut output = OsString::from("/OUT:");
                    output.push(&plan.output);
                    args.push(output);
                }
                let index = plan.inputs[0].index + usize::from(flavor == Flavor::Msvc);
                args.splice(index..index, runtime(dir, &plan, target, kind)?);
            }
        }
    } else {
        if config.disabled && !plan.query {
            let mut magic = Vec::with_capacity(pack::PROBE_BYTES);
            for input in &plan.inputs {
                magic.clear();
                if let Ok(file) = fs::File::open(&input.path)
                    && file
                        .take(pack::PROBE_BYTES as u64)
                        .read_to_end(&mut magic)
                        .is_ok()
                {
                    bitcode |= pack::is_bitcode(&magic);
                    if let Some(target) = pack::Target::detect(&magic) {
                        plan.arm = target.arm();
                        plan.mingw = plan.flavor != Flavor::Msvc && target.windows();
                        break;
                    }
                }
            }
        }
        if !converted {
            args = original;
        }
    }
    let zig_cc = aot_zig.is_some() && flavor == Flavor::Cc;
    let mut cmd = aot_zig
        .or(rust_linker)
        .unwrap_or_else(|| backend::command(&plan, &config, bitcode, &mut args));
    let zigbuild = backend::is_zig(&cmd);
    if !config.disabled && !plan.query {
        let zig = zig_cc || zigbuild;
        options(&mut args, &config, &plan, &stats, zig);
        // Zig rejects --no-insert-timestamp but honors SOURCE_DATE_EPOCH.
        if zig && plan.mingw && config.deterministic && env::var_os("SOURCE_DATE_EPOCH").is_none() {
            cmd.env("SOURCE_DATE_EPOCH", "0");
        }
        if config.deterministic && flavor == Flavor::Msvc {
            pdb = DebugDatabase::prepare(&mut args, &plan)?;
        }
    }
    let generic_lld = is_generic_lld(cmd.get_program());
    // The generic LLD driver chooses its command-line grammar before expanding
    // response files. Keep the dispatch arguments on the actual command line.
    if args.first().is_some_and(|v| v == "-flavor") && args.len() >= 2 {
        if generic_lld {
            cmd.args(&args[..2]);
        }
        args.drain(..2);
    } else if generic_lld {
        cmd.arg("-flavor").arg(if flavor == Flavor::Msvc {
            "link"
        } else {
            "gnu"
        });
    }
    cmd.env("_PACKLD_ACTIVE", "1");
    if response::needs_file(&args, zigbuild) {
        response::attach(
            &mut cmd,
            &args,
            plan.flavor == Flavor::Msvc,
            zigbuild,
            staging.path()?,
        )?;
    } else {
        cmd.args(&args);
    }
    if config.trace {
        eprintln!(
            "packld: backend={:?} flavor={:?} codec=Plz jobs={} inputs={} members={} assets={} raw={} packed={} fixups={} shuffle_saved={} bitcode={} prelink_ms={:.3}{}",
            cmd.get_program(),
            plan.flavor,
            config.jobs,
            plan.inputs.len(),
            stats.members,
            stats.assets,
            stats.raw,
            stats.packed,
            stats.fixups,
            stats.shuffle_saved,
            bitcode || plan.plugin,
            start.elapsed().as_secs_f64() * 1000.0,
            encoder::timings()
        );
    }
    #[cfg(windows)]
    let status = if mold::is_mold(cmd.get_program())
        && let Some(arg0) = mold::target_arg0(flavor, plan.mingw, plan.arm)
    {
        mold::spawn(&cmd, arg0)
    } else if flavor == Flavor::Msvc && !plan.query && msvc::is_link(cmd.get_program()) {
        msvc::run(&mut cmd)
    } else {
        cmd.status()
    };
    #[cfg(not(windows))]
    let status = if mold::is_mold(cmd.get_program())
        && let Some(arg0) = mold::target_arg0(flavor, plan.mingw, plan.arm)
    {
        mold::spawn(&cmd, arg0)
    } else {
        cmd.status()
    };
    let status =
        status.with_context(|| format!("running {:?} (PACKLD_REAL_LINKER)", cmd.get_program()))?;
    if status.success() {
        if let Some(database) = pdb {
            database.publish()?;
        }
        if !config.disabled
            && !plan.query
            && (!plan.policy.shared || plan.policy.native_aot)
            && config.code != Code::Off
        {
            let img_start = Instant::now();
            if let Some(code_stats) = image::pack_image(&plan.output, &config, &stats, flavor)?
                && config.trace
            {
                eprintln!(
                    "packld: code_raw={} code_packed={} code_saved={} target={:?} code_prefix={} decode_jobs={} bcj_blocks={} bcj_saved={} parallel_assets={} image_ms={:.3}{}",
                    code_stats.raw,
                    code_stats.packed,
                    code_stats.saved,
                    code_stats.target,
                    code_stats.prefix,
                    code_stats.decode_jobs,
                    code_stats.bcj_blocks,
                    code_stats.bcj_saved,
                    code_stats.parallel_assets,
                    img_start.elapsed().as_secs_f64() * 1000.0,
                    encoder::timings()
                );
            }
        }
    }
    Ok(status)
}

fn is_generic_lld(program: &OsStr) -> bool {
    let Some(stem) = Path::new(program).file_stem().and_then(OsStr::to_str) else {
        return false;
    };
    let lower = stem.to_ascii_lowercase();
    let base = lower
        .rsplit_once('-')
        .filter(|(_, v)| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .map_or(lower.as_str(), |(base, _)| base);
    matches!(base, "lld" | "rust-lld")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_lld_detection_handles_versioned_binaries() {
        for name in [
            "lld",
            "LLD.EXE",
            "rust-lld",
            "/usr/bin/lld-19",
            "lld-20.exe",
        ] {
            assert!(is_generic_lld(OsStr::new(name)), "{name}");
        }
        for name in [
            "ld.lld",
            "ld.lld-19",
            "lld-link",
            "lld-link-19",
            "mold",
            "wild",
        ] {
            assert!(!is_generic_lld(OsStr::new(name)), "{name}");
        }
    }
}
