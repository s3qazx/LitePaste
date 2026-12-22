"""在隔离便携副本中验证 Windows 可执行文件或本地发布包，不访问桌面剪贴板。"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess
import uuid
import zipfile

from PIL import Image, ImageDraw, ImageFont


PROJECT = Path(__file__).resolve().parents[1]
MODELS = "ocr/models/ppocr-v5-mobile"
ASSETS = {
    "dll": "ocr/onnxruntime.dll",
    "det": f"{MODELS}/ch_PP-OCRv5_det_mobile.onnx",
    "rec": f"{MODELS}/ch_PP-OCRv5_rec_mobile.onnx",
    "cls": f"{MODELS}/ch_ppocr_mobile_v2.0_cls_mobile.onnx",
    "dict": f"{MODELS}/ppocrv5_dict.txt",
}
BUNDLE_FILES = {
    "litepaste.exe", "BUILD-INFO.json", "README.md", "CHANGELOG.md",
    "docs/LICENSE.txt", "docs/PRIVACY.md", "docs/THIRD-PARTY-NOTICES.txt",
    "docs/accessibility.md", *ASSETS.values(),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def verify_assets(root, manifest):
    # 逐项绑定路径、来源和固定哈希。仅读取下载脚本，不执行脚本或连接网络。
    script = (PROJECT / ".github/scripts/fetch-ocr-assets.ps1").read_text(encoding="utf-8")
    ort = dict(re.findall(r"(?m)^\$(ortUrl|ortDllSha)\s*=\s*'([^']+)'", script))
    pins = {ASSETS["dll"]: (ort["ortUrl"], ort["ortDllSha"])}
    models = re.findall(
        r"Rel\s*=\s*'([^']+)'\s+Url\s*=\s*'(https://[^']+)'\s+Sha256\s*=\s*'([a-f0-9]{64})'",
        script,
    )
    pins.update({f"ocr/{rel}": (source, digest) for rel, source, digest in models})
    entries = manifest["files"]
    require(sorted(item["path"] for item in entries) == sorted(ASSETS.values()),
            "OCR 清单文件缺失、重复或包含额外条目")
    for item in entries:
        name = item["path"]
        require(pins.get(name) == (item["source"], item["sha256"]),
                f"OCR 来源或哈希与仓库固定值不符 {name}")
        path = root / name
        require(path.stat().st_size == item["size"] and sha256(path) == item["sha256"],
                f"OCR 文件校验失败 {name}")


def verify_setup(path):
    # Inno Setup 的引导程序可能为 x86，即使安装目标为 x64。
    with path.open("rb") as stream:
        require(stream.read(2) == b"MZ", "安装器缺少 DOS 头")
        stream.seek(60)
        offset, = struct.unpack("<I", stream.read(4))
        require(64 <= offset <= path.stat().st_size - 26, "安装器 PE 偏移无效")
        stream.seek(offset)
        signature, machine, sections, flags, magic = struct.unpack("<4sHH14xHH", stream.read(26))
        require(signature == b"PE\0\0" and sections > 0 and flags & 2 and not flags & 0x2000
                and (machine, magic) in {(0x14C, 0x10B), (0x8664, 0x20B)},
                "安装器不是有效的 x86/x64 Windows 可执行文件")


def is_release_dir(folder):
    dist = PROJECT / "dist"
    return folder == dist or (folder.parent == dist and re.fullmatch(r"r[1-9][0-9]*", folder.name) is not None)


def unpack(archive, root, version):
    archive = archive.resolve(strict=True)
    name = f"LitePaste-v{version}-windows-x64"
    require(is_release_dir(archive.parent) and archive.name == f"{name}.zip", "请指定 dist 下对应版本的本地 ZIP")
    setup = archive.with_name(f"{name}-setup.exe")
    sums = archive.with_suffix(".sha256").read_text(encoding="ascii").splitlines()
    hashes = [sha256(archive), sha256(setup)]
    require(sums == [f"{hashes[0]}  {archive.name}", f"{hashes[1]}  {setup.name}"],
            "ZIP 或安装器的 SHA-256 清单不匹配")
    verify_setup(setup)
    with zipfile.ZipFile(archive) as bundle:
        expected = {f"{name}/{path}" for path in BUNDLE_FILES}
        entries = bundle.infolist()
        require(len(entries) == len(expected)
                and {entry.filename.replace("\\", "/") for entry in entries} == expected,
                "便携包文件缺失、重复或包含未知条目")
        for entry in entries:
            target = root / entry.filename.replace("\\", "/").split("/", 1)[1]
            target.parent.mkdir(parents=True, exist_ok=True)
            with bundle.open(entry) as source, target.open("xb") as dest:
                shutil.copyfileobj(source, dest)  # 完整读取并校验 CRC
    info = json.loads((root / "BUILD-INFO.json").read_text(encoding="utf-8"))
    require(info["version"] == version and info["artifacts"] == [archive.name, setup.name],
            "发布包版本或产物名不符")
    require(info["exe_sha256"] == sha256(root / "litepaste.exe"), "便携包 EXE 哈希不符")
    return info["ocr_bundle"], {"sha256": hashes[0], "setup_sha256": hashes[1],
                               "files": len(entries), "installer_pe": True}


def check_diagnostics(exe, out, version, launch):
    # 伪造包含路径与内容的诊断字段，检查两种输出均只含预期的匿名统计。
    diagnostics = exe.parent / "config/diagnostics"
    diagnostics.mkdir(parents=True)
    event = {"component": "private-user", "event": "private-content", "code": r"C:\private\file.txt"}
    (diagnostics / "events.jsonl").write_text(json.dumps(event) + "\n", encoding="utf-8")
    report = out / "diagnose.json"
    result = launch("--diagnose", "--diagnose-out", report, timeout=8)
    expected = {
        "version": version, "portable": True, "data_root": "未配置自定义目录",
        "database_exists": False, "size": "unknown", "quick_check": "not_checked",
        "clips_fts_and_triggers": None, "bak_prev": False, "corrupt": False,
        "onnxruntime": True, "ppocr_v5_mobile": True, "last_crash": None,
        "event_counts": {"other/other/other": 1},
    }
    require(json.loads(report.read_bytes()) == expected, "诊断报告未脱敏或便携环境异常")
    require(not result.stderr and (not result.stdout or json.loads(result.stdout) == expected),
            "诊断进程输出了非预期内容")


def check_ocr(root, out, launch):
    sample = out / "fixture.png"
    image = Image.new("RGB", (790, 170), "white")
    font = ImageFont.truetype("arialbd.ttf", 72)
    ImageDraw.Draw(image).text((32, 26), "LITEPASTE 2026", font=font, fill="black")
    image.save(sample)
    init = {"cmd": "init", **{key: str(root / path) for key, path in ASSETS.items()}}
    lines = [init, {"cmd": "ocr", "image_path": str(sample)}, {"cmd": "quit"}]
    request = "".join(json.dumps(line) + "\n" for line in lines).encode("utf-8")
    result = launch("--ocr-worker", input=request, timeout=45)
    answers = [json.loads(line) for line in result.stdout.splitlines()]
    require(len(answers) == 3 and all(a["ok"] for a in answers), "OCR 初始化、推理或退出失败")
    require("".join(answers[1]["text"].upper().split()) == "LITEPASTE2026", "OCR 合成图识别结果不符")
    return answers


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("archive", type=Path, nargs="?", help="dist 下的便携 ZIP")
    source.add_argument("--exe", type=Path, help="本机编译的 litepaste.exe")
    parser.add_argument("--assets", type=Path, default=PROJECT / "target/ocr-assets")
    args = parser.parse_args()

    cargo = (PROJECT / "Cargo.toml").read_text(encoding="utf-8")
    version = re.search(r'(?m)^version = "([^"]+)"', cargo)[1]
    tag = f"smoke-{uuid.uuid4().hex[:16]}"
    out = PROJECT / "target/validation" / tag
    require(out.resolve() == out, "验证目录不能通过链接重定向")
    root = out / "app"
    root.mkdir(parents=True)
    exe = root / "litepaste.exe"
    if args.archive:
        manifest, summary = unpack(args.archive, root, version)
    else:
        manifest = json.loads((args.assets / "ocr-manifest.json").read_text(encoding="utf-8"))
        shutil.copyfile(args.exe, exe)
        for name in ASSETS.values():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(args.assets / name, root / name)
        summary = {}
    verify_assets(root, manifest)
    (root / "portable.txt").touch(exist_ok=False)

    def launch(*flags, **kwargs):
        # --ocr-worker 必须是首个参数，进程退出且返回 0 后才继续。
        return subprocess.run(
            [exe, *flags, "--instance-id", tag], cwd=out, capture_output=True,
            check=True, creationflags=subprocess.CREATE_NO_WINDOW, **kwargs,
        )

    check_diagnostics(exe, out, version, launch)
    answers = check_ocr(root, out, launch)
    require(not any(out.rglob("*.db*")), "诊断或 OCR 创建了数据库")
    summary.update(instance_id=tag, version=version, exe_sha256=sha256(exe), ocr=answers,
                   diagnose=True, redacted=True, database_created=False, clean_exit=True)
    (out / "verification.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
