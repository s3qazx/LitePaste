#[path = "crates/litepaste-core/src/icon.rs"]
mod icon;

use std::{env, ffi::OsString, fs, path::PathBuf, process::Command};

fn windres_runnable(candidate: &OsString) -> bool {
    Command::new(candidate)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

fn find_gnu_windres() -> Option<String> {
    if let Some(rc) = env::var_os("RC").filter(|v| !v.is_empty()) {
        return windres_runnable(&rc).then(|| rc.to_string_lossy().into_owned());
    }
    if let Some(wr) = env::var_os("WINDRES").filter(|v| !v.is_empty()) {
        return windres_runnable(&wr).then(|| wr.to_string_lossy().into_owned());
    }
    for name in ["windres", "x86_64-w64-mingw32-windres"] {
        let candidate = OsString::from(name);
        if windres_runnable(&candidate) {
            return Some(name.to_string());
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=crates/litepaste-core/src/icon.rs");
    println!("cargo:rerun-if-env-changed=CI");
    println!("cargo:rerun-if-env-changed=RC");
    println!("cargo:rerun-if-env-changed=RC_PATH");
    println!("cargo:rerun-if-env-changed=WINDRES");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let icon_path = PathBuf::from(env::var_os("OUT_DIR").expect("缺少 OUT_DIR")).join("litepaste.ico");
    let ico_bytes = icon::build_multi_size_ico();
    if fs::read(&icon_path).ok().as_deref() != Some(ico_bytes.as_slice()) {
        fs::write(&icon_path, ico_bytes).expect("生成 ICO 失败");
    }
    let gnu_windres = if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        match find_gnu_windres() {
            Some(tool) => Some(tool),
            None => {
                if env::var("CI").as_deref() == Ok("true")
                    && env::var("PROFILE").as_deref() == Ok("release")
                {
                    panic!("CI Release 需要可运行的 windres");
                }
                println!("cargo:warning=未找到可运行的 windres，跳过 Windows PE 资源嵌入");
                return;
            }
        }
    } else {
        None
    };
    let mut resource = winresource::WindowsResource::new();
    resource.set_manifest(include_str!("litepaste.manifest"));
    println!("cargo:rerun-if-changed=litepaste.manifest");
    if let Some(tool) = gnu_windres {
        resource.set_windres_path(&tool);
    }
    resource.set_icon(icon_path.to_str().expect("图标路径不是 UTF-8"));
    resource.set("FileDescription", "LitePaste 轻量剪贴板工作台");
    resource.set("CompanyName", "LitePaste");
    resource.set("LegalCopyright", "Copyright (c) 2026 LitePaste Contributors (s3qazx). MIT License.");
    resource.set("InternalName", "litepaste");
    resource.set("ProductName", "LitePaste");
    resource.set("OriginalFilename", "litepaste.exe");
    resource.compile().expect("编译 Windows PE 资源失败");
}
