//! Generates and links Windows version resources for the Release executable.
//!
//! The installer's DisplayVersion must match the EXE metadata. We derive both
//! from `CARGO_PKG_VERSION` so the version has a single source of truth. The
//! resource compiler is discovered from the local toolchain; when it is not
//! available (non-Windows build hosts) the build still succeeds without the
//! resource rather than breaking cross-platform checks.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn version_tuple(version: &str) -> (u16, u16, u16, u16) {
    let mut parts = version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<u16>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn rc_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = env::var_os("RC_EXE") {
        candidates.push(PathBuf::from(path));
    }
    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path) {
            candidates.push(dir.join("rc.exe"));
        }
    }
    // Windows SDK installations: pick the newest kit directory available.
    if let Some(program_files) = env::var_os("ProgramFiles(x86)") {
        let root = PathBuf::from(program_files).join(r"Windows Kits\10\bin");
        if let Ok(entries) = fs::read_dir(&root) {
            let mut dirs: Vec<_> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
            for dir in dirs {
                candidates.push(dir.join("x64").join("rc.exe"));
            }
        }
    }
    candidates
}

fn find_rc() -> Option<PathBuf> {
    rc_candidates().into_iter().find(|p| p.is_file())
}

fn resource_script(version: &str) -> String {
    let (a, b, c, d) = version_tuple(version);
    // Numeric constants avoid requiring Windows SDK include paths in `rc.exe`.
    // Resource name `1` is the RT_VERSION id Windows looks up; using the
    // symbolic VS_VERSION_INFO without windows.h would create a *named*
    // resource that FileVersionInfo cannot find.
    format!(
        r#"1 VERSIONINFO
 FILEVERSION {a},{b},{c},{d}
 PRODUCTVERSION {a},{b},{c},{d}
 FILEFLAGSMASK 0x3fL
 FILEFLAGS 0x0L
 FILEOS 0x00040004L
 FILETYPE 0x00000001L
 FILESUBTYPE 0x00000000L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "RustyText"
            VALUE "FileDescription", "RustyText - low-footprint selection toolbar"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "rustytext"
            VALUE "LegalCopyright", "GPL-3.0-or-later"
            VALUE "OriginalFilename", "rustytext.exe"
            VALUE "ProductName", "RustyText"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
1 ICON "app.ico"
"#
    )
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=resource compiler not found; EXE version info omitted");
        return;
    };
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR must be set"));
    let script = out.join("rustytext-version.rc");
    let resource = out.join("rustytext-version.res");
    // Embed the application artwork as
    // resource id 1, which both the tray and gpui-kit's Windows backend load.
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let icon_src = manifest_dir.join("assets").join("app.ico");
    assert!(
        icon_src.is_file(),
        "missing application icon {}",
        icon_src.display()
    );
    fs::copy(&icon_src, out.join("app.ico")).expect("copy application icon");
    println!("cargo:rerun-if-changed=assets/app.ico");
    fs::write(&script, resource_script(&version)).expect("write version rc");
    let status = Command::new(&rc)
        .current_dir(&out)
        .arg("/nologo")
        .arg("/fo")
        .arg(&resource)
        .arg(&script)
        .status()
        .unwrap_or_else(|e| panic!("failed to run {}: {}", rc.display(), e));
    assert!(status.success(), "rc.exe failed for {}", script.display());
    println!("cargo:rustc-link-arg={}", resource.display());
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    println!("cargo:rerun-if-env-changed=RC_EXE");
}

#[cfg(test)]
mod tests {
    use super::version_tuple;

    #[test]
    fn parses_semver_into_resource_tuple() {
        assert_eq!(version_tuple("0.1.0"), (0, 1, 0, 0));
        assert_eq!(version_tuple("1.2.3"), (1, 2, 3, 0));
        assert_eq!(version_tuple("2.0.0-beta.1"), (2, 0, 0, 1));
    }
}
