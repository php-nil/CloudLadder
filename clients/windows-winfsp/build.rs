fn main() {
    // WinFsp 的 DLL 不在系统 PATH 中：使用 MSVC delay-load，运行时由 winfsp_wrs::init() 按注册表路径加载。
    winfsp_wrs_build::build();

    // 嵌入应用图标（Exe 图标 / 桌面快捷方式 / 任务栏）
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/brand/app.ico");
    embed_icon();
}

/// 用 Windows SDK 的 rc.exe 把 assets/brand/app.ico 编译为资源并链接进可执行文件。
#[cfg(windows)]
fn embed_icon() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico = manifest.join("../../assets/brand/app.ico");
    let ico = ico.canonicalize().unwrap_or(ico);
    if !ico.is_file() {
        println!("cargo:warning=未找到 {}，跳过图标嵌入", ico.display());
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=未找到 rc.exe（Windows SDK），跳过图标嵌入");
        return;
    };
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_file = out_dir.join("cld_icon.rc");
    let res_file = out_dir.join("cld_icon.res");
    let ico_escaped = ico.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(&rc_file, format!("1 ICON \"{ico_escaped}\"\n")).unwrap();
    println!("cargo:rerun-if-changed={}", rc_file.display());

    let out = Command::new(&rc)
        .args(["/nologo", "/fo"])
        .arg(&res_file)
        .arg(&rc_file)
        .output();
    match out {
        Ok(o) if o.status.success() => {
            // .res 是 COFF 资源，MSVC 链接器可直接接收，rustc 会原样转交给 link.exe
            println!("cargo:rustc-link-arg-bins={}", res_file.display());
        }
        Ok(o) => println!(
            "cargo:warning=rc.exe 编译图标失败（已跳过）：{}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => println!("cargo:warning=运行 rc.exe 失败（已跳过）：{e}"),
    }
}

#[cfg(windows)]
fn find_rc() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    if let Some(rc) = std::env::var_os("RC") {
        let p = PathBuf::from(rc);
        if p.is_file() {
            return Some(p);
        }
    }
    let pf86 = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let bin = pf86.join("Windows Kits").join("10").join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&bin)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    for v in versions.into_iter().rev() {
        let candidate = v.join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
