#!/usr/bin/env python3
from __future__ import annotations

import argparse
from pathlib import Path

from PIL import Image


def render(source: Image.Image, size: int, opacity: float) -> Image.Image:
    image = source.copy()
    image.thumbnail((round(size * 0.875), round(size * 0.875)), Image.Resampling.LANCZOS)
    if opacity != 1.0:
        alpha = image.getchannel("A").point(lambda value: round(value * opacity))
        image.putalpha(alpha)
    canvas = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    canvas.alpha_composite(image, ((size - image.width) // 2, (size - image.height) // 2))
    return canvas


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("source", type=Path)
    parser.add_argument("output_dir", type=Path)
    parser.add_argument("qpkg_name")
    args = parser.parse_args()
    args.output_dir.mkdir(parents=True, exist_ok=True)
    source = Image.open(args.source).convert("RGBA")
    for size, opacity, suffix in ((64, 1.0, ""), (80, 1.0, "_80"), (64, 0.45, "_gray")):
        output = args.output_dir / f"{args.qpkg_name}{suffix}.png"
        render(source, size, opacity).save(output, format="PNG", optimize=True)
        print(f"{output}: {size}x{size} RGBA")


if __name__ == "__main__":
    main()
