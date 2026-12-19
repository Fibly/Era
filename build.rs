use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(era_stream_uploads)");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let icon = manifest.join("icons").join("icon.ico");
    let local_icon = out_dir.join("app-icon.ico");
    fs::copy(&icon, &local_icon).expect("failed to copy Era's Windows icon");

    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let mut parts = version
        .split('.')
        .take(4)
        .map(|part| part.parse::<u16>().unwrap_or(0))
        .collect::<Vec<_>>();
    parts.resize(4, 0);
    let numeric = format!("{},{},{},{}", parts[0], parts[1], parts[2], parts[3]);
    let rc_source = format!(
        r#"1 ICON "app-icon.ico"
1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Moonshift"
      VALUE "FileDescription", "Era"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "era"
      VALUE "OriginalFilename", "era.exe"
      VALUE "ProductName", "Era"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let rc_path = out_dir.join("app.rc");
    let res_path = out_dir.join("app.res");
    fs::write(&rc_path, rc_source).expect("failed to write the Windows resource script");

    let rc = find_rc().expect(
        "rc.exe was not found; install the Windows SDK or set the RC environment variable",
    );
    let status = Command::new(&rc)
        .current_dir(&out_dir)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .unwrap_or_else(|error| panic!("failed to run {}: {error}", rc.display()));
    if !status.success() {
        panic!("rc.exe failed to compile Era's Windows icon resource");
    }
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn find_rc() -> Option<PathBuf> {
    if let Some(path) = env::var_os("RC").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(path);
    }
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };
    let mut roots = Vec::new();
    if let Some(dir) = env::var_os("WindowsSdkDir") {
        roots.push(PathBuf::from(dir).join("bin"));
    }
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(dir) = env::var_os(var) {
            roots.push(PathBuf::from(dir).join("Windows Kits").join("10").join("bin"));
        }
    }
    let mut matches = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path().join(arch).join("rc.exe");
            if candidate.is_file() {
                matches.push(candidate);
            }
        }
    }
    matches.sort();
    if let Some(path) = matches.pop() {
        return Some(path);
    }
    let output = Command::new("where").arg("rc.exe").output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(Path::new)
        .filter(|path| path.is_file())
        .map(Path::to_path_buf)
}
