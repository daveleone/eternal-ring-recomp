//! Zero-prerequisite C compiler acquisition and parallel compilation of
//! `generated/*.c` into `gamecode.dll` / `libgamecode.so`.

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ZIG_VERSION: &str = "0.14.1";

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const ZIG_ARCHIVE_URL: &str = "https://ziglang.org/download/0.14.1/zig-x86_64-windows-0.14.1.zip";
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const ZIG_ARCHIVE_SHA256: &str = "554f5378228923ffd558eac35e21af020c73789d87afeabf4bfd16f2e6feed2c";
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const ZIG_ARCHIVE_SIZE: u64 = 82_229_343;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ZIG_ARCHIVE_URL: &str = "https://ziglang.org/download/0.14.1/zig-x86_64-linux-0.14.1.tar.xz";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ZIG_ARCHIVE_SHA256: &str = "24aeeec8af16c381934a6cd7d95c807a8cb2cf7df9fa40d359aa884195c4716c";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ZIG_ARCHIVE_SIZE: u64 = 49_086_504;

#[derive(Debug, Clone)]
pub enum CompilerKind {
    Zig,
    Clang,
}

#[derive(Debug, Clone)]
pub struct Compiler {
    pub path: PathBuf,
    pub kind: CompilerKind,
    pub cache_dir: PathBuf,
}

impl Compiler {
    pub fn description(&self) -> String {
        match self.kind {
            CompilerKind::Zig => format!("zig cc ({})", self.path.display()),
            CompilerKind::Clang => format!("clang ({})", self.path.display()),
        }
    }

    fn base_cmd(&self) -> Command {
        let mut cmd = Command::new(&self.path);
        if matches!(self.kind, CompilerKind::Zig) {
            cmd.arg("cc");
            let global = self.cache_dir.join("zig-global-cache");
            let local = self.cache_dir.join("zig-local-cache");
            let _ = fs::create_dir_all(&global);
            let _ = fs::create_dir_all(&local);
            cmd.env("ZIG_GLOBAL_CACHE_DIR", &global);
            cmd.env("ZIG_LOCAL_CACHE_DIR", &local);
        }
        hide_console(&mut cmd);
        cmd
    }
}

pub fn cache_root() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("eternal-ring-setup");
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
            return PathBuf::from(xdg).join("eternal-ring-setup");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".cache").join("eternal-ring-setup");
        }
    }
    std::env::temp_dir().join("eternal-ring-setup")
}

fn classify_compiler(path: &Path) -> CompilerKind {
    let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    if name == "zig" || name.starts_with("zig-") {
        CompilerKind::Zig
    } else {
        CompilerKind::Clang
    }
}

fn zig_exe_name() -> &'static str {
    if cfg!(windows) { "zig.exe" } else { "zig" }
}

/// Locate an existing compiler or download the pinned portable Zig toolchain.
pub fn ensure_compiler(
    custom_path: Option<&Path>,
    cancel: &AtomicBool,
    mut on_log: impl FnMut(String),
    mut on_download_progress: impl FnMut(u64, u64),
) -> Result<Compiler> {
    let cache_dir = cache_root();
    fs::create_dir_all(&cache_dir).with_context(|| format!("creating cache dir {}", cache_dir.display()))?;

    // 1. User-selected compiler override.
    if let Some(p) = custom_path {
        ensure!(p.exists(), "selected compiler does not exist: {}", p.display());
        let kind = classify_compiler(p);
        on_log(format!("Using selected compiler: {}", p.display()));
        return Ok(Compiler { path: p.to_path_buf(), kind, cache_dir });
    }

    // 2. ER_CC environment override.
    if let Some(cc) = std::env::var_os("ER_CC") {
        let p = PathBuf::from(cc);
        let kind = classify_compiler(&p);
        on_log(format!("Using ER_CC compiler: {}", p.display()));
        return Ok(Compiler { path: p, kind, cache_dir });
    }

    // 3. Offline bundle next to the setup executable: tools/zig/zig(.exe)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let bundled = dir.join("tools").join("zig").join(zig_exe_name());
            if bundled.exists() {
                on_log(format!("Using bundled Zig compiler: {}", bundled.display()));
                return Ok(Compiler { path: bundled, kind: CompilerKind::Zig, cache_dir });
            }
        }
    }

    // 4. System zig on PATH (self-contained on both Windows and Linux).
    if let Some(sys_zig) = probe_command(zig_exe_name(), &["version"]) {
        on_log(format!("Using system Zig: {}", sys_zig.display()));
        return Ok(Compiler { path: sys_zig, kind: CompilerKind::Zig, cache_dir });
    }

    // 5. System clang (PATH, or LLVM's default Windows install path), verified with
    //    a quick shared-library link probe so a clang without a Windows SDK/linker
    //    falls through cleanly to portable Zig.
    if let Some(sys_clang) = find_working_clang(&cache_dir) {
        on_log(format!("Using system clang: {}", sys_clang.display()));
        return Ok(Compiler { path: sys_clang, kind: CompilerKind::Clang, cache_dir });
    }

    // 6. Cached Zig in %LOCALAPPDATA%/eternal-ring-setup/zig-<ver>/
    let zig_dir = cache_dir.join(format!("zig-{ZIG_VERSION}"));
    if let Some(found) = find_zig_in_dir(&zig_dir) {
        on_log(format!("Using cached Zig {ZIG_VERSION}: {}", found.display()));
        return Ok(Compiler { path: found, kind: CompilerKind::Zig, cache_dir });
    }

    // 7. Download pinned Zig archive (verified by SHA-256).
    download_and_extract_zig(&cache_dir, &zig_dir, cancel, &mut on_log, &mut on_download_progress)?;
    let found = find_zig_in_dir(&zig_dir)
        .with_context(|| format!("extracted Zig archive in {} did not contain {}", zig_dir.display(), zig_exe_name()))?;
    Ok(Compiler { path: found, kind: CompilerKind::Zig, cache_dir })
}

fn find_working_clang(cache_dir: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = vec![PathBuf::from("clang")];
    #[cfg(windows)]
    {
        let llvm = PathBuf::from(r"C:\Program Files\LLVM\bin\clang.exe");
        if llvm.exists() {
            candidates.push(llvm);
        }
    }

    for candidate in candidates {
        if probe_clang_shared_link(&candidate, cache_dir) {
            return Some(candidate);
        }
    }
    None
}

fn probe_clang_shared_link(clang: &Path, cache_dir: &Path) -> bool {
    let probe_dir = cache_dir.join(format!("clang-probe-{}", std::process::id()));
    if fs::create_dir_all(&probe_dir).is_err() {
        return false;
    }
    let src = probe_dir.join("probe.c");
    let out = probe_dir.join(if cfg!(windows) { "probe.dll" } else { "libprobe.so" });
    let code = if cfg!(windows) {
        "__declspec(dllexport) int er_probe(void) { return 1; }\n"
    } else {
        "int er_probe(void) { return 1; }\n"
    };
    let ok = fs::write(&src, code).is_ok() && {
        let mut cmd = Command::new(clang);
        cmd.args(["-O2", "-std=c11", "-shared"]);
        #[cfg(not(windows))]
        cmd.arg("-fPIC");
        cmd.arg(&src).arg("-o").arg(&out);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        hide_console(&mut cmd);
        cmd.status().is_ok_and(|s| s.success()) && out.exists()
    };
    let _ = fs::remove_dir_all(&probe_dir);
    ok
}

fn probe_command(program: &str, args: &[&str]) -> Option<PathBuf> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdout(Stdio::null()).stderr(Stdio::null());
    hide_console(&mut cmd);
    if cmd.status().is_ok_and(|s| s.success()) {
        Some(PathBuf::from(program))
    } else {
        None
    }
}

fn find_zig_in_dir(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join(zig_exe_name());
    if direct.exists() {
        return Some(direct);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let nested = entry.path().join(zig_exe_name());
        if nested.exists() {
            return Some(nested);
        }
    }
    None
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn download_and_extract_zig(
    cache_dir: &Path,
    zig_dir: &Path,
    cancel: &AtomicBool,
    on_log: &mut impl FnMut(String),
    on_progress: &mut impl FnMut(u64, u64),
) -> Result<()> {
    on_log(format!("Downloading portable C compiler (Zig {ZIG_VERSION})..."));
    let part = cache_dir.join(format!("zig-{ZIG_VERSION}.part"));
    let response = ureq::get(ZIG_ARCHIVE_URL).call().with_context(|| {
        format!(
            "could not download Zig {ZIG_VERSION} from {ZIG_ARCHIVE_URL} (are you offline?). \
             You can place Zig in tools/zig/ or use 'Locate compiler...' to pick a local zig or clang."
        )
    })?;

    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(ZIG_ARCHIVE_SIZE);

    let mut reader = response.into_body().into_reader();
    let mut out = File::create(&part).with_context(|| format!("creating {}", part.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut downloaded = 0u64;

    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(out);
            let _ = fs::remove_file(&part);
            bail!("Cancelled by user");
        }
        let n = reader.read(&mut buf).context("reading Zig download stream")?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        downloaded += n as u64;
        on_progress(downloaded, total.max(downloaded));
    }
    drop(out);

    let actual_sha = format!("{:x}", hasher.finalize());
    if actual_sha != ZIG_ARCHIVE_SHA256 {
        let _ = fs::remove_file(&part);
        bail!(
            "SHA-256 mismatch for downloaded Zig {ZIG_VERSION}: expected {ZIG_ARCHIVE_SHA256}, got {actual_sha}"
        );
    }
    on_log(format!("Verified Zig {ZIG_VERSION} SHA-256; extracting..."));

    let staging = cache_dir.join(format!("zig-{ZIG_VERSION}.extracting"));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;

    #[cfg(target_os = "windows")]
    extract_zip(&part, &staging, cancel)?;
    #[cfg(target_os = "linux")]
    extract_tar_xz(&part, &staging, cancel)?;

    let _ = fs::remove_file(&part);
    let _ = fs::remove_dir_all(zig_dir);
    fs::rename(&staging, zig_dir)
        .with_context(|| format!("moving extracted Zig into {}", zig_dir.display()))?;
    on_log(format!("Zig {ZIG_VERSION} ready."));
    Ok(())
}

#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
)))]
fn download_and_extract_zig(
    _cache_dir: &Path,
    _zig_dir: &Path,
    _cancel: &AtomicBool,
    _on_log: &mut impl FnMut(String),
    _on_progress: &mut impl FnMut(u64, u64),
) -> Result<()> {
    bail!("Automatic Zig download is only configured for x86_64 Windows and Linux. Use 'Locate compiler...' to select zig or clang.");
}

#[cfg(target_os = "windows")]
fn extract_zip(archive_path: &Path, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    let file = File::open(archive_path)?;
    let mut zip = zip::ZipArchive::new(file).context("opening Zig zip archive")?;
    for i in 0..zip.len() {
        if cancel.load(Ordering::Relaxed) {
            bail!("Cancelled by user");
        }
        let mut entry = zip.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let target = dest.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)?;
            std::io::copy(&mut entry, &mut out)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn extract_tar_xz(archive_path: &Path, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    let file = File::open(archive_path)?;
    let dec = xz2::read::XzDecoder::new(file);
    let mut archive = tar::Archive::new(dec);
    for entry in archive.entries()? {
        if cancel.load(Ordering::Relaxed) {
            bail!("Cancelled by user");
        }
        let mut entry = entry?;
        entry.unpack_in(dest)?;
    }
    Ok(())
}

/// Compile `c_files` in parallel into `obj_dir` and link into `output_lib`.
pub fn compile_and_link(
    compiler: &Compiler,
    c_files: &[PathBuf],
    include_dir: &Path,
    obj_dir: &Path,
    output_lib: &Path,
    cancel: &AtomicBool,
    on_compile_progress: impl Fn(usize, usize) + Send + Sync,
    on_link_start: impl FnOnce(),
) -> Result<()> {
    fs::create_dir_all(obj_dir)?;
    let total = c_files.len();
    let jobs = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 12);

    let next_idx = AtomicUsize::new(0);
    let done_count = AtomicUsize::new(0);
    let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let obj_files: Mutex<Vec<(usize, PathBuf)>> = Mutex::new(Vec::with_capacity(total));
    let on_compile_progress = Arc::new(on_compile_progress);

    std::thread::scope(|s| {
        for _ in 0..jobs {
            let next_idx = &next_idx;
            let done_count = &done_count;
            let first_err = &first_err;
            let obj_files = &obj_files;
            let on_compile_progress = Arc::clone(&on_compile_progress);
            s.spawn(move || loop {
                if cancel.load(Ordering::Relaxed) || first_err.lock().unwrap().is_some() {
                    break;
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= total {
                    break;
                }
                let src = &c_files[idx];
                let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("unit");
                let obj = obj_dir.join(format!("{stem}.o"));
                match compile_one(compiler, src, include_dir, &obj, cancel) {
                    Ok(()) => {
                        obj_files.lock().unwrap().push((idx, obj));
                        let done = done_count.fetch_add(1, Ordering::Relaxed) + 1;
                        on_compile_progress(done, total);
                    }
                    Err(e) => {
                        let mut guard = first_err.lock().unwrap();
                        if guard.is_none() {
                            *guard = Some(e);
                        }
                        break;
                    }
                }
            });
        }
    });

    if cancel.load(Ordering::Relaxed) {
        bail!("Cancelled by user");
    }
    if let Some(err) = first_err.into_inner().unwrap() {
        return Err(err);
    }

    let mut objs = obj_files.into_inner().unwrap();
    objs.sort_by_key(|(idx, _)| *idx);
    let obj_paths: Vec<PathBuf> = objs.into_iter().map(|(_, p)| p).collect();

    on_link_start();
    link_shared(compiler, &obj_paths, output_lib, cancel)?;

    ensure!(
        output_lib.exists(),
        "{} was compiled but disappeared immediately — your antivirus may have quarantined it.",
        output_lib.display()
    );
    Ok(())
}

fn compile_one(
    compiler: &Compiler,
    src: &Path,
    include_dir: &Path,
    obj: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut cmd = compiler.base_cmd();
    if matches!(compiler.kind, CompilerKind::Zig) {
        #[cfg(target_os = "windows")]
        cmd.args(["-target", "x86_64-windows-gnu"]);
        #[cfg(target_os = "linux")]
        cmd.args(["-target", "x86_64-linux-gnu"]);
    }
    cmd.args([
        "-c",
        "-O2",
        "-std=c11",
        "-fno-strict-aliasing",
        "-fno-math-errno",
        "-DPS2RECOMP_DYNAMIC",
        "-w",
    ]);
    #[cfg(not(windows))]
    cmd.args(["-fPIC", "-fvisibility=hidden"]);
    cmd.arg("-I").arg(include_dir);
    cmd.arg(src);
    cmd.arg("-o").arg(obj);
    run_cancellable(cmd, cancel).with_context(|| format!("compiling {}", src.display()))
}

fn link_shared(
    compiler: &Compiler,
    objs: &[PathBuf],
    output_lib: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut cmd = compiler.base_cmd();
    if matches!(compiler.kind, CompilerKind::Zig) {
        #[cfg(target_os = "windows")]
        cmd.args(["-target", "x86_64-windows-gnu"]);
        #[cfg(target_os = "linux")]
        cmd.args(["-target", "x86_64-linux-gnu"]);
    }
    cmd.arg("-shared");
    for o in objs {
        cmd.arg(o);
    }
    #[cfg(not(windows))]
    cmd.arg("-lm");
    cmd.arg("-o").arg(output_lib);
    run_cancellable(cmd, cancel).with_context(|| format!("linking {}", output_lib.display()))
}

fn run_cancellable(mut cmd: Command, cancel: &AtomicBool) -> Result<()> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().context("spawning compiler process")?;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Cancelled by user");
        }
        if let Some(status) = child.try_wait()? {
            let output = child.wait_with_output()?;
            if !status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                let detail = if !stderr.trim().is_empty() { stderr } else { stdout };
                bail!("compiler exited with {status}:\n{}", detail.trim());
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(windows)]
fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_cmd: &mut Command) {}
