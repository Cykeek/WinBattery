// Embed a VERSIONINFO block so the executables carry the product name. Windows
// shells — Task Manager, Explorer's Properties, the service list — read this
// resource; without it they fall back to the file name.
//
// No crates and no new tools: the Windows SDK's rc.exe, which every MSVC build
// already depends on, compiles the .rc written here. When rc.exe cannot be
// found the build continues without the resource and says so.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Embed `WinBattery` metadata into the binary this build script belongs to.
pub fn embed(product: &str, file_name: &str, description: &str, internal: &str, company: &str) {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RC");
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        let shared = Path::new(&manifest)
            .join("..")
            .join("..")
            .join("build")
            .join("version_resource.rs");
        println!("cargo:rerun-if-changed={}", shared.display());
    }

    let out = match std::env::var("OUT_DIR") {
        Ok(value) => PathBuf::from(value),
        Err(_) => return,
    };
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);

    let rc_file = out.join("version.rc");
    let res_file = out.join("version.res");
    let text = format!(
        "1 VERSIONINFO\n\
         FILEVERSION {major},{minor},{patch},0\n\
         PRODUCTVERSION {major},{minor},{patch},0\n\
         FILEOS 0x40004\n\
         FILETYPE 0x1\n\
         BEGIN\n\
           BLOCK \"StringFileInfo\"\n\
           BEGIN\n\
             BLOCK \"040904B0\"\n\
             BEGIN\n\
               VALUE \"CompanyName\", \"{company}\"\n\
               VALUE \"FileDescription\", \"{description}\"\n\
               VALUE \"FileVersion\", \"{version}\"\n\
               VALUE \"InternalName\", \"{internal}\"\n\
               VALUE \"LegalCopyright\", \"{company}\"\n\
               VALUE \"OriginalFilename\", \"{file_name}\"\n\
               VALUE \"ProductName\", \"{product}\"\n\
               VALUE \"ProductVersion\", \"{version}\"\n\
             END\n\
           END\n\
           BLOCK \"VarFileInfo\"\n\
           BEGIN\n\
             VALUE \"Translation\", 0x0409, 1200\n\
           END\n\
         END\n"
    );
    if std::fs::write(&rc_file, text).is_err() {
        return;
    }

    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe not found: {file_name} will carry no version resource");
        return;
    };
    match Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
    {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg={}", res_file.display());
        }
        Ok(status) => println!(
            "cargo:warning=rc.exe failed ({status}): {file_name} will carry no version resource"
        ),
        Err(error) => println!(
            "cargo:warning=could not run rc.exe ({error}): {file_name} will carry no version resource"
        ),
    }
}

fn find_rc() -> Option<PathBuf> {
    if let Ok(value) = std::env::var("RC") {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for directory in path.split(';') {
            let candidate = Path::new(directory).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };
    let programs = std::env::var("ProgramFiles(x86)").ok()?;
    let kits = PathBuf::from(programs)
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(kits)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    versions.sort();
    versions.reverse();
    for version in versions {
        let candidate = version.join(arch).join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
