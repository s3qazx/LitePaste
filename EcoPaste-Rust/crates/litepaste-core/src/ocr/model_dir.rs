use std::fs;
use std::path::{Component, Path, PathBuf};

/// 解析后的本地 ONNX PP-OCR 模型集合
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModelPack {
    pub root_dir: PathBuf,
    pub det_path: PathBuf,
    pub rec_path: PathBuf,
    pub cls_path: Option<PathBuf>,
    pub dict_path: Option<PathBuf>,
}

/// 返回按优先级排列的默认 OCR 资产根目录列表（便携包同级 `ocr/` 优先，其次本机配置父目录下 `ocr/`）
pub fn default_ocr_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.join("ocr"));
        }
    }
    if let Ok(cfg) = crate::storage::Storage::app_config_dir() {
        if let Some(parent) = cfg.parent() {
            let local = parent.join("ocr");
            if !roots.iter().any(|r| r == &local) {
                roots.push(local);
            }
        }
    }
    roots
}

/// 定位 `onnxruntime.dll`：严格优先程序随包受信任 `ocr/` 与本机应用配置 `ocr/` 目录，
/// 禁止向上探测模型目录的父/祖父目录（防止在 Downloads 等共享目录触发 DLL 劫持）。
pub fn find_onnxruntime_dll(custom_model_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for root in default_ocr_roots() {
        candidates.push(root.join("onnxruntime.dll"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("onnxruntime.dll"));
        }
    }
    // 仅在非管理员提权状态下，才允许回退加载用户显式模型目录自身同级的 onnxruntime.dll
    if !crate::win_hooks::is_current_process_elevated() {
        if let Some(dir) = custom_model_dir {
            candidates.push(dir.join("onnxruntime.dll"));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 定位并解析本地 ONNX 模型文件夹：若 `custom_dir` 非空则严格校验该目录，否则自动查找随包默认目录
pub fn resolve_active_model_pack(custom_dir: &str) -> Result<ResolvedModelPack, String> {
    let trimmed = custom_dir.trim();
    if !trimmed.is_empty() {
        return resolve_model_dir(Path::new(trimmed));
    }
    for root in default_ocr_roots() {
        for rel in ["models/ppocr-v5-mobile", "models"] {
            let dir = root.join(rel);
            if dir.is_dir() {
                if let Ok(pack) = resolve_model_dir(&dir) {
                    return Ok(pack);
                }
            }
        }
    }
    Err("未找到随包默认 ONNX 模型目录（ocr/models/ppocr-v5-mobile）".into())
}

/// 解析指定目录内的 PP-OCR 模型文件：支持 `model.json` 显式映射与文件名启发式匹配
pub fn resolve_model_dir(dir: &Path) -> Result<ResolvedModelPack, String> {
    if !dir.is_dir() {
        return Err(format!("模型目录不存在：{}", dir.display()));
    }
    let manifest_path = dir.join("model.json");
    if manifest_path.is_file() {
        return resolve_from_manifest(dir, &manifest_path);
    }

    let mut onnx_files = Vec::new();
    let mut txt_files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("读取模型目录失败: {e}"))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_file() {
            continue;
        }
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if ext == "onnx" {
            onnx_files.push(path);
        } else if ext == "txt" {
            txt_files.push(path);
        }
    }
    onnx_files.sort();
    txt_files.sort();

    let match_name = |p: &Path, needles: &[&str]| -> bool {
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        needles.iter().any(|n| name.contains(n))
    };

    let det_path = onnx_files
        .iter()
        .find(|p| match_name(p, &["det"]))
        .cloned()
        .ok_or_else(|| "模型目录中未找到检测模型（*det*.onnx）".to_string())?;
    let rec_path = onnx_files
        .iter()
        .find(|p| match_name(p, &["rec"]))
        .cloned()
        .ok_or_else(|| "模型目录中未找到识别模型（*rec*.onnx）".to_string())?;
    let cls_path = onnx_files
        .iter()
        .find(|p| match_name(p, &["cls", "ori"]))
        .cloned();
    let dict_path = txt_files
        .iter()
        .find(|p| match_name(p, &["dict", "keys", "key", "char", "vocab"]))
        .cloned()
        .or_else(|| if txt_files.len() == 1 { txt_files.first().cloned() } else { None });

    Ok(ResolvedModelPack {
        root_dir: dir.to_path_buf(),
        det_path,
        rec_path,
        cls_path,
        dict_path,
    })
}

fn safe_relative_file(base: &Path, raw: &str, label: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("model.json 中 {label} 不能为空"));
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(format!("model.json 中 {label} 仅允许目录内相对路径，禁止路径穿越"));
    }
    let full = base.join(rel);
    if !full.is_file() {
        return Err(format!("model.json 指定的 {label} 不存在：{trimmed}"));
    }
    // 校验规范化后的真实路径仍在 base 目录内，防 NTFS 符号链接/目录联接逃逸
    let canon_base = base
        .canonicalize()
        .map_err(|e| format!("解析模型目录规范路径失败: {e}"))?;
    let canon_full = full
        .canonicalize()
        .map_err(|e| format!("解析 {label} 规范路径失败: {e}"))?;
    if !canon_full.starts_with(&canon_base) {
        return Err(format!("model.json 中 {label} 指向目录外部，已拒绝"));
    }
    Ok(full)
}

fn resolve_from_manifest(dir: &Path, manifest_path: &Path) -> Result<ResolvedModelPack, String> {
    let raw = fs::read_to_string(manifest_path).map_err(|e| format!("读取 model.json 失败: {e}"))?;
    let json: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("解析 model.json 失败: {e}"))?;
    let det_str = json["det"].as_str().ok_or("model.json 缺少 det 字段")?;
    let rec_str = json["rec"].as_str().ok_or("model.json 缺少 rec 字段")?;
    let det_path = safe_relative_file(dir, det_str, "det")?;
    let rec_path = safe_relative_file(dir, rec_str, "rec")?;
    let cls_path = match json["cls"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => Some(safe_relative_file(dir, v, "cls")?),
        None => None,
    };
    let dict_path = match json["dict"]
        .as_str()
        .or_else(|| json["keys"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(v) => Some(safe_relative_file(dir, v, "dict")?),
        None => None,
    };
    Ok(ResolvedModelPack {
        root_dir: dir.to_path_buf(),
        det_path,
        rec_path,
        cls_path,
        dict_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("litepaste-modeldir-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn heuristic_matches_ppocrv5_files() {
        let dir = temp_dir("heuristic");
        fs::write(dir.join("ch_PP-OCRv5_det_mobile.onnx"), b"det").unwrap();
        fs::write(dir.join("ch_PP-OCRv5_rec_mobile.onnx"), b"rec").unwrap();
        fs::write(dir.join("ch_ppocr_mobile_v2.0_cls_mobile.onnx"), b"cls").unwrap();
        fs::write(dir.join("ppocrv5_dict.txt"), b"a\nb\n").unwrap();

        let pack = resolve_model_dir(&dir).unwrap();
        assert_eq!(pack.det_path.file_name().unwrap(), "ch_PP-OCRv5_det_mobile.onnx");
        assert_eq!(pack.rec_path.file_name().unwrap(), "ch_PP-OCRv5_rec_mobile.onnx");
        assert_eq!(
            pack.cls_path.as_ref().unwrap().file_name().unwrap(),
            "ch_ppocr_mobile_v2.0_cls_mobile.onnx"
        );
        assert_eq!(pack.dict_path.as_ref().unwrap().file_name().unwrap(), "ppocrv5_dict.txt");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_override_and_traversal_rejection() {
        let dir = temp_dir("manifest");
        fs::write(dir.join("a.onnx"), b"1").unwrap();
        fs::write(dir.join("b.onnx"), b"2").unwrap();
        fs::write(dir.join("vocab.txt"), b"x\n").unwrap();
        fs::write(
            dir.join("model.json"),
            r#"{"det":"a.onnx","rec":"b.onnx","dict":"vocab.txt"}"#,
        )
        .unwrap();
        let pack = resolve_model_dir(&dir).unwrap();
        assert_eq!(pack.det_path, dir.join("a.onnx"));
        assert_eq!(pack.rec_path, dir.join("b.onnx"));
        assert_eq!(pack.cls_path, None);
        assert_eq!(pack.dict_path, Some(dir.join("vocab.txt")));

        fs::write(
            dir.join("model.json"),
            r#"{"det":"../escape.onnx","rec":"b.onnx"}"#,
        )
        .unwrap();
        assert!(resolve_model_dir(&dir).unwrap_err().contains("禁止路径穿越"));

        fs::write(
            dir.join("model.json"),
            r#"{"det":"C:\\Windows\\system32\\evil.onnx","rec":"b.onnx"}"#,
        )
        .unwrap();
        assert!(resolve_model_dir(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
