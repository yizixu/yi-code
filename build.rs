use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let obj = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("native.o");
        let status = Command::new("xcrun")
            .args([
                "clang",
                "-fobjc-arc",
                "-fblocks",
                "-mmacosx-version-min=14.0",
                "-c",
                "macos/native.m",
                "-o",
            ])
            .arg(&obj)
            .status()
            .expect("无法启动 clang");
        assert!(status.success(), "macOS 原生视图编译失败");
        println!("cargo:rerun-if-changed=macos/native.m");
        println!("cargo:rustc-link-arg-bin=yi-code={}", obj.display());
        for framework in ["AppKit", "PDFKit", "WebKit"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        return;
    }

    println!("cargo:rerun-if-changed=assets/yi-code.rc");
    println!("cargo:rerun-if-changed=assets/yi-code.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && env::var("PROFILE").as_deref() == Ok("debug")
    {
        println!("cargo:rustc-link-arg-bin=yi-code=/STACK:4194304");
    }

    let Some(rc) = find_rc() else {
        println!("cargo:warning=未找到 Windows SDK rc.exe，跳过内嵌应用图标");
        return;
    };

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("yi-code.res");
    let status = Command::new(&rc)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg("assets/yi-code.rc")
        .status()
        .expect("无法启动 rc.exe");
    assert!(status.success(), "rc.exe 编译应用图标资源失败");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn find_rc() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = fs::read_dir(kits_bin)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("x64").join("rc.exe"))
        .filter(|path| path.is_file())
        .collect();
    versions.sort();
    versions.pop()
}
