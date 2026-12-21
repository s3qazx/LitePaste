"""验证本地便携包的诊断短路、模型推理和正常退出。只在测试副本旁放置 portable.txt。"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import zipfile

from PIL import Image, ImageDraw, ImageFont
import psutil


def verify(archive):
    project = Path(__file__).resolve().parents[1]
    out = project / "target" / "validation" / f"bundle-{os.getpid()}"
    out.mkdir(parents=True)
    if not archive.is_relative_to(project / "dist"):
        raise ValueError("请指定 dist 下的本地包")
    checksum = archive.with_suffix(".sha256").read_text(encoding="ascii").split()[0]
    assert hashlib.sha256(archive.read_bytes()).hexdigest() == checksum
    with zipfile.ZipFile(archive, "r") as z:
        assert z.testzip() is None and len(z.infolist()) == 12
        z.extractall(out)
    root = out / archive.stem
    exe = root / "litepaste.exe"
    metadata = json.loads((root / "BUILD-INFO.json").read_text(encoding="utf-8"))
    assert metadata["exe_sha256"] == hashlib.sha256(exe.read_bytes()).hexdigest()
    for item in metadata["ocr_bundle"]["files"]:
        assert hashlib.sha256((root / item["path"]).read_bytes()).hexdigest() == item["sha256"]
    (root / "portable.txt").touch()
    report = out / "diagnose.json"
    launch = dict(cwd=out, capture_output=True, check=True, creationflags=subprocess.CREATE_NO_WINDOW)
    subprocess.run([exe, "--diagnose", "--diagnose-out", report], timeout=8, **launch)
    results = json.loads(report.read_text(encoding="utf-8"))
    assert results["version"] == metadata["version"]
    assert results["onnxruntime"] and results["ppocr_v5_mobile"]
    assert not list(root.rglob("*.db*"))
    image = Image.new("RGB", (790, 170), "white")
    font = ImageFont.truetype("arialbd.ttf", 72)
    ImageDraw.Draw(image).text((32, 26), "LITEPASTE 2026", font=font, fill="black")
    sample = out / "fixture.png"
    image.save(sample)
    ocr = root / "ocr"
    models = ocr / "models" / "ppocr-v5-mobile"
    init = dict(cmd="init", dll=str(ocr / "onnxruntime.dll"),
                det=str(models / "ch_PP-OCRv5_det_mobile.onnx"),
                rec=str(models / "ch_PP-OCRv5_rec_mobile.onnx"),
                cls=str(models / "ch_ppocr_mobile_v2.0_cls_mobile.onnx"),
                dict=str(models / "ppocrv5_dict.txt"))
    lines = [init, {"cmd": "ocr", "image_path": str(sample)}, {"cmd": "quit"}]
    request = "".join(json.dumps(line) + "\n" for line in lines).encode("utf-8")
    result = subprocess.run([exe, "--ocr-worker"], input=request, timeout=45, **launch)
    answers = [json.loads(line) for line in result.stdout.splitlines()]
    assert len(answers) == 3 and all(a["ok"] for a in answers), answers
    assert "".join(answers[1]["text"].upper().split()) == "LITEPASTE2026", answers
    assert not list(root.rglob("*.db*"))
    assert not any(p.info["exe"] == str(exe) for p in psutil.process_iter(["exe"]))
    summary = {"sha256": checksum, "version": results["version"], "ocr": answers,
               "diagnose": True, "files": 12, "database_created": False, "clean_exit": True}
    (out / "verification.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    print(json.dumps(summary))


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(strict=True))
