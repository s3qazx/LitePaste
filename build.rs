#[path = "src/icon.rs"]
mod icon;

use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    slint_build::compile("ui/app.slint").expect("Slint UI 编译失败");
    println!("cargo:rerun-if-changed=src/icon.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let icon_path = PathBuf::from(env::var_os("OUT_DIR").expect("缺少 OUT_DIR")).join("litepaste.ico");
    fs::write(&icon_path, icon::build_multi_size_ico()).expect("生成 ICO 失败");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu")
        && Command::new("windres").arg("--version").output().is_err()
    {
        println!("cargo:warning=未找到可运行的 windres，跳过 Windows PE 资源嵌入");
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon(icon_path.to_str().expect("图标路径不是 UTF-8"));
    resource.set("FileDescription", "LitePaste 轻量剪贴板工作台");
    resource.set("CompanyName", "LitePaste");
    resource.set("LegalCopyright", "Copyright (c) 2026 LitePaste Contributors (s3qazx). MIT License.");
    resource.set("InternalName", "litepaste");
    resource.set("ProductName", "LitePaste");
    resource.set("OriginalFilename", "litepaste.exe");
    resource.compile().expect("编译 Windows PE 资源失败");
}
