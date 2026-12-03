// Puts the TV icon and a description into the exe (shown in Explorer and on the taskbar).
// Optional: without a resource compiler the app still builds, only without its own icon.
use std::path::PathBuf;
use std::process::Command;

fn windres() -> Option<PathBuf> {
    if Command::new("windres").arg("--version").output().is_ok() {
        return Some("windres".into());
    }
    let mut spots = vec![PathBuf::from(r"C:\msys64\mingw64\bin\windres.exe"), PathBuf::from(r"C:\msys64\ucrt64\bin\windres.exe")];
    if let Ok(rd) = std::fs::read_dir(r"C:\Qt\Tools") {
        spots.extend(rd.flatten().map(|e| e.path().join("bin").join("windres.exe")));
    }
    spots.into_iter().find(|p| p.exists())
}

fn main() {
    println!("cargo:rerun-if-changed=assets/tv.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/tv.ico").set("FileDescription", "TV Control").set("ProductName", "TV Control");
        if let Err(e) = res.compile() {
            println!("cargo:warning=exe icon skipped: {e}");
        }
        return;
    }
    // GNU toolchain: windres cannot cope with spaces in folder names, so work in a temp folder
    let Some(windres) = windres() else {
        println!("cargo:warning=exe icon skipped: windres not found");
        return;
    };
    let dir = std::env::temp_dir().join("tv-control-res");
    let _ = std::fs::create_dir_all(&dir);
    if std::fs::copy("assets/tv.ico", dir.join("tv.ico")).is_err() {
        return;
    }
    let rc = r#"1 ICON "tv.ico"
1 VERSIONINFO
FILEVERSION 2,0,0,0
PRODUCTVERSION 2,0,0,0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "TV Control"
      VALUE "ProductName", "TV Control"
      VALUE "FileVersion", "2.0.0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#;
    let _ = std::fs::write(dir.join("res.rc"), rc);
    let mut cmd = Command::new(&windres);
    if let Some(bin) = PathBuf::from(&windres).parent().filter(|p| !p.as_os_str().is_empty()) {
        // windres runs gcc's preprocessor from its own folder
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{};{path}", bin.display()));
    }
    let ok = cmd
        .current_dir(&dir)
        .args(["-i", "res.rc", "-O", "coff", "-o", "res.o"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        println!("cargo:rustc-link-arg={}", dir.join("res.o").display());
    } else {
        println!("cargo:warning=exe icon skipped: windres failed");
    }
}
