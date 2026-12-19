#!/usr/bin/env python3
"""生成通云梯 Logo 的位图产物：
  assets/brand/app.ico         多尺寸应用图标（16/20/24/32/40/48/64/96/128/256，PNG 压缩条目）
  assets/brand/logo-256.png    256px 图标（圆角外透明）
  assets/brand/logo-lockup.png 横版标志（透明底）

依赖：本机 Chromium/Chrome（可用环境变量 CHROME_BIN 指定）、Python 3（仅标准库）。
SVG 源文件：assets/brand/logo.svg、assets/brand/logo-lockup.svg。
"""
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BRAND = ROOT / "assets" / "brand"
LOGO_SVG = BRAND / "logo.svg"
LOCKUP_SVG = BRAND / "logo-lockup.svg"
ICO_OUT = BRAND / "app.ico"
PNG_OUT = BRAND / "logo-256.png"
LOCKUP_OUT = BRAND / "logo-lockup.png"
SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
PAD = 16

CHROME_CANDIDATES = [
    os.environ.get("CHROME_BIN", ""),
    r"C:\pf\chromium\chrome.exe",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
]


def find_chrome() -> str:
    for c in CHROME_CANDIDATES:
        if c and Path(c).is_file():
            return c
    for name in ("chromium", "chrome", "google-chrome", "msedge"):
        p = shutil.which(name)
        if p:
            return p
    raise SystemExit("未找到 Chromium/Chrome，可用 CHROME_BIN 环境变量指定")


def screenshot(chrome: str, html_text: str, width: int, height: int, out_png: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="cld-icon-") as td:
        html = Path(td) / "page.html"
        html.write_text(html_text, encoding="utf-8")
        args = [
            chrome,
            "--headless=new",
            "--disable-gpu",
            "--hide-scrollbars",
            "--force-device-scale-factor=1",
            "--no-first-run",
            "--no-default-browser-check",
            f"--user-data-dir={Path(td) / 'profile'}",
            f"--window-size={width},{height}",
            "--default-background-color=00000000",
            f"--screenshot={out_png}",
            html.as_uri(),
        ]
        r = subprocess.run(args, capture_output=True, text=True, timeout=90)
        if not out_png.is_file():
            raise SystemExit(f"渲染失败（{width}x{height}）：{r.stderr.strip()[:400]}")


def decode_png_rgba(path: Path):
    """最小 PNG 解码（仅支持 8-bit RGB/RGBA、非隔行），返回 (w, h, channels, pixels)。"""
    data = path.read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise SystemExit(f"{path.name} 不是 PNG")
    pos = 8
    idat = b""
    w = h = bitdepth = colortype = None
    while pos < len(data):
        (length,) = struct.unpack(">I", data[pos : pos + 4])
        ctype = data[pos + 4 : pos + 8]
        chunk = data[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR":
            w, h, bitdepth, colortype, _, _, interlace = struct.unpack(">IIBBBBB", chunk)
            if bitdepth != 8 or interlace != 0 or colortype not in (2, 6):
                raise SystemExit(f"不支持的 PNG 格式：bitdepth={bitdepth} colortype={colortype} interlace={interlace}")
        elif ctype == b"IDAT":
            idat += chunk
        elif ctype == b"IEND":
            break
    ch = 4 if colortype == 6 else 3
    raw = zlib.decompress(idat)
    stride = w * ch
    out = bytearray(h * stride)
    prev = bytearray(stride)
    p = 0
    for y in range(h):
        ft = raw[p]
        p += 1
        line = bytearray(raw[p : p + stride])
        p += stride
        if ft == 1:
            for i in range(ch, stride):
                line[i] = (line[i] + line[i - ch]) & 0xFF
        elif ft == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif ft == 3:
            for i in range(stride):
                a = line[i - ch] if i >= ch else 0
                line[i] = (line[i] + ((a + prev[i]) >> 1)) & 0xFF
        elif ft == 4:
            for i in range(stride):
                a = line[i - ch] if i >= ch else 0
                b = prev[i]
                c = prev[i - ch] if i >= ch else 0
                pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                line[i] = (line[i] + pr) & 0xFF
        elif ft != 0:
            raise SystemExit(f"未知 PNG 滤波类型 {ft}")
        out[y * stride : (y + 1) * stride] = line
        prev = line
    return w, h, ch, out


def encode_png(w: int, h: int, rgba: bytes) -> bytes:
    """把 RGBA8 像素编码为 PNG（filter 0，单 IDAT）。"""
    stride = w * 4
    raw = b"".join(b"\x00" + rgba[y * stride : (y + 1) * stride] for y in range(h))

    def chunk(tag: bytes, payload: bytes) -> bytes:
        return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def build_ico(pngs, out: Path) -> None:
    """把各尺寸 PNG 打包为 ICO（Vista+ 支持 PNG 条目）。"""
    count = len(pngs)
    header = struct.pack("<HHH", 0, 1, count)
    entries = b""
    blobs = b""
    offset = 6 + 16 * count
    for size, blob in pngs:
        b = size if size < 256 else 0
        entries += struct.pack("<BBBBHHII", b, b, 0, 0, 1, 32, len(blob), offset + len(blobs))
        blobs += blob
    out.write_bytes(header + entries + blobs)


def main() -> None:
    chrome = find_chrome()
    BRAND.mkdir(parents=True, exist_ok=True)

    # 一次截图渲染全部尺寸：透明画布上按纵向排布各尺寸图标，再从截图中裁出
    positions = []
    y = PAD
    for size in SIZES:
        positions.append((size, PAD, y))
        y += size + 12
    page_w = PAD + max(SIZES) + PAD
    page_h = y + 4
    imgs = "".join(
        f'<img src="{LOGO_SVG.as_uri()}" width="{s}" height="{s}" '
        f'style="position:absolute;left:{x}px;top:{ty}px;display:block">'
        for s, x, ty in positions
    )
    html_text = (
        "<!doctype html><html><body style=\"margin:0;background:transparent;overflow:hidden\">" + imgs + "</body></html>"
    )

    with tempfile.TemporaryDirectory(prefix="cld-icon-out-") as td:
        sheet = Path(td) / "sheet.png"
        screenshot(chrome, html_text, page_w, page_h, sheet)
        sw, sh, ch, px = decode_png_rgba(sheet)
        if (sw, sh) != (page_w, page_h) or ch != 4:
            raise SystemExit(f"透明画布截图异常：{sw}x{sh} ch={ch}（期望 {page_w}x{page_h} RGBA）")
        if px[3] != 0:
            raise SystemExit(f"画布背景不是透明（corner alpha={px[3]}）")

        pngs = []
        for size, x, ty in positions:
            crop = bytearray()
            for row in range(size):
                start = ((ty + row) * sw + x) * 4
                crop += px[start : start + size * 4]
            # 校验：圆角外透明、中心不透明
            corner = crop[3]
            center = crop[((size // 2) * size + size // 2) * 4 + 3]
            if corner != 0:
                raise SystemExit(f"{size}px 圆角外不透明（corner alpha={corner}）")
            if center != 255:
                raise SystemExit(f"{size}px 中心不透明异常（center alpha={center}）")
            blob = encode_png(size, size, bytes(crop))
            pngs.append((size, blob))
            if size == 256:
                PNG_OUT.write_bytes(blob)
        build_ico(pngs, ICO_OUT)
        print(f"已生成 {ICO_OUT.relative_to(ROOT)}（{len(pngs)} 个尺寸：{', '.join(map(str, SIZES))}）")

        lockup_html = (
            "<!doctype html><html><body style=\"margin:0;background:transparent;overflow:hidden\">"
            f'<img src="{LOCKUP_SVG.as_uri()}" width="1280" height="400" style="display:block">'
            "</body></html>"
        )
        screenshot(chrome, lockup_html, 1280, 400, LOCKUP_OUT)
        print(f"已生成 {PNG_OUT.relative_to(ROOT)}、{LOCKUP_OUT.relative_to(ROOT)}")


if __name__ == "__main__":
    sys.exit(main())
