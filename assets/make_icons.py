#!/usr/bin/env python3
"""Gera os ícones de cada sistema a partir de icon.png. Requer o ImageMagick."""
import pathlib, shutil, struct, subprocess

OUT = pathlib.Path(__file__).parent
MAGICK = shutil.which("magick") or shutil.which("convert")

def render(*args):
    return subprocess.run([MAGICK, str(OUT / "icon.png"), *args], check=True, capture_output=True).stdout

(OUT / "icon-256.png").write_bytes(render("-resize", "256x256", "-strip", "png32:-"))
render("-define", "icon:auto-resize=256,64,48,32,24,16", str(OUT / "icon.ico"))

def mac(size):
    """O macOS espera uma margem em volta do desenho: 824 de cada 1024 pixels."""
    inner = round(size * 832 / 1024)
    return render("-resize", f"{inner}x{inner}", "-background", "none", "-gravity", "center",
                  "-extent", f"{size}x{size}", "-strip", "png32:-")

# O .icns é um contêiner simples de PNGs.
sizes = {b"icp4": 16, b"icp5": 32, b"ic11": 32, b"ic12": 64, b"ic07": 128, b"ic13": 256,
         b"ic08": 256, b"ic14": 512, b"ic09": 512, b"ic10": 1024}
images = {size: mac(size) for size in set(sizes.values())}
parts = b"".join(kind + struct.pack(">I", len(images[s]) + 8) + images[s] for kind, s in sizes.items())
(OUT / "icon.icns").write_bytes(b"icns" + struct.pack(">I", len(parts) + 8) + parts)
