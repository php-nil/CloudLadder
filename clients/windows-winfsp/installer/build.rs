fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../../assets/brand/app.ico");
    embed_icon();
    resolve_payload();
}

/// 安装器内嵌负载（客户端与 WinFsp MSI 的 gzip）路径解析：
/// 默认取仓库 `dist/payload/`，可用环境变量 `CLD_PAYLOAD_DIR` 覆盖；
/// 统一转成绝对路径并通过编译期环境变量传给 `main.rs`，避免源码硬编码相对路径。
fn resolve_payload() {
    use std::path::PathBuf;
    println!("cargo:rerun-if-env-changed=CLD_PAYLOAD_DIR");
    let payload_dir = std::env::var_os("CLD_PAYLOAD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
                .join("../../../dist/payload")
        });
    for (env_key, file_name) in [
        ("CLD_PAYLOAD_CLIENT_GZ", "cld.exe.gz"),
        ("CLD_PAYLOAD_WINFSP_MSI_GZ", "winfsp.msi.gz"),
    ] {
        let path = payload_dir.join(file_name);
        if !path.is_file() {
            panic!(
                "缺少安装包负载 {}：请先运行 scripts/build.sh（或 scripts/prepare_payload.py），或用 CLD_PAYLOAD_DIR 指定负载目录",
                path.display()
            );
        }
        let path = path.canonicalize().unwrap_or(path);
        println!("cargo:rustc-env={env_key}={}", path.display());
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

/// 用 Windows SDK 的 rc.exe 把 assets/brand/app.ico 编译为资源并链接进安装程序（同时作为 Uninstall.exe 的图标）。
#[cfg(windows)]
fn embed_icon() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico = manifest.join("../../../assets/brand/app.ico");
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
    let rc_file = out_dir.join("cld_setup_icon.rc");
    let res_file = out_dir.join("cld_setup_icon.res");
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
