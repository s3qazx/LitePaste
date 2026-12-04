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
    fs::write(&icon_path, make_icon()).expect("生成 ICO 失败");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu")
        && Command::new("windres").arg("--version").output().is_err()
    {
        println!("cargo:warning=未找到可运行的 windres，跳过 Windows PE 资源嵌入");
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon(icon_path.to_str().expect("图标路径不是 UTF-8"));
    resource.set("FileDescription", "LitePaste 轻量剪贴板工作台");
    resource.set("ProductName", "LitePaste");
    resource.set("OriginalFilename", "litepaste.exe");
    resource.compile().expect("编译 Windows PE 资源失败");
}

fn make_icon() -> Vec<u8> {
    // ICO 使用 32bpp BGRA DIB + 1bpp AND mask，保留完整透明度。
    let size = 32usize;
    let pixels = icon::generate_app_icon_rgba();
    let dib_size = 40 + size * size * 4 + size * 4;
    let mut output = Vec::with_capacity(22 + dib_size);
    for value in [0u16, 1, 1] { output.extend(value.to_le_bytes()); }
    output.extend([32, 32, 0, 0]);
    output.extend(1u16.to_le_bytes());
    output.extend(32u16.to_le_bytes());
    output.extend((dib_size as u32).to_le_bytes());
    output.extend(22u32.to_le_bytes());
    for value in [40u32, 32, 64] { output.extend(value.to_le_bytes()); }
    output.extend(1u16.to_le_bytes());
    output.extend(32u16.to_le_bytes());
    for value in [0u32, (size * size * 4) as u32, 0, 0, 0, 0] { output.extend(value.to_le_bytes()); }
    for y in (0..size).rev() {
        for x in 0..size {
            let i = (y * size + x) * 4;
            output.extend([pixels[i + 2], pixels[i + 1], pixels[i], pixels[i + 3]]);
        }
    }
    output.resize(22 + dib_size, 0);
    output
}
