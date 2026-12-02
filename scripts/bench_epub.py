#!/usr/bin/env python3
"""真实 EPUB 的布局 / 光栅基准。

用法：
    scripts/bench_epub.py /path/to/*.epub [--font PATH] [--reps N]

输出（每本书取字形最多的那一章）：
    parse_ms    打开 EPUB + 解析字体，不含排版
    layout_ms   整章排版，已减去 parse_ms
    us/glyph    布局吞吐
    page_ms     单独光栅第 0 页（含 PPM 编码；相对布局的增量）
    cover_ms    封面页（通常一张整页图）的光栅耗时

数字与机器强相关；只用来对比同一台机器上的前后变化，不做跨机器比较。
"""
import argparse
import glob
import re
import statistics
import subprocess
import sys
import time


def run(binary, args):
    t0 = time.perf_counter()
    r = subprocess.run([binary, "layout", *args], capture_output=True, text=True)
    return (time.perf_counter() - t0) * 1000, r.stdout or r.stderr


def median_ms(binary, args, reps):
    times = [run(binary, args)[0] for _ in range(reps + 1)]
    return statistics.median(times[1:])


def stat(text, key):
    m = re.search(rf"{key}=(\d+)", text)
    return int(m.group(1)) if m else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("books", nargs="+")
    ap.add_argument("--font", default=None)
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--bin", default="./target/release/ebook")
    a = ap.parse_args()

    extra = ["--font", a.font] if a.font else []
    books = []
    for pattern in a.books:
        books.extend(glob.glob(pattern))
    books = sorted(set(books))
    if not books:
        sys.exit("no epub matched")

    print(
        f"{'book':22}{'parsed':>8}{'layout':>8}{'us/glyph':>9}"
        f"{'glyphs':>8}{'pages':>7}{'dirty':>7}{'page_ms':>9}{'cover_ms':>9}"
    )
    total_layout = total_glyphs = 0
    for book in books:
        parse, _ = run(a.bin, [book, "--spine", "0", "--stats", *extra])
        parse_ms = median_ms(a.bin, [book, "--spine", "0", "--stats", *extra], 3)

        best = (0, 0, "")
        spine = 0
        for spine in range(64):
            _, out = run(a.bin, [book, "--spine", str(spine), "--stats", *extra])
            if "error" in out[:8] or stat(out, "glyphs") is None:
                break
            glyphs = stat(out, "glyphs")
            if glyphs > best[0]:
                best = (glyphs, spine, out)
        if best[0] == 0:
            print(f"{book:22}  no text chapter")
            continue
        glyphs, spine, out = best
        raw = median_ms(a.bin, [book, "--spine", str(spine), "--stats", *extra], a.reps)
        layout = max(0.0, raw - parse_ms)
        page = median_ms(
            a.bin,
            [book, "--spine", str(spine), "--ppm", "/tmp/bench_epub.ppm", *extra],
            3,
        ) - raw
        cover = median_ms(
            a.bin,
            [book, "--spine", "0", "--ppm", "/tmp/bench_epub.ppm", *extra],
            3,
        ) - median_ms(a.bin, [book, "--spine", "0", "--stats", *extra], 3)
        total_layout += layout
        total_glyphs += glyphs
        name = book.rsplit("/", 1)[-1]
        print(
            f"{name:22}{parse_ms:>8.1f}{layout:>8.1f}"
            f"{layout * 1000 / max(glyphs, 1):>9.2f}{glyphs:>8}"
            f"{stat(out, 'pages'):>7}{stat(out, 'dirty'):>7}"
            f"{page:>9.1f}{cover:>9.1f}"
        )
    print(
        f"{'TOTAL (layout)':22}{'':>8}{total_layout:>8.1f}"
        f"{total_layout * 1000 / max(total_glyphs, 1):>9.2f}{total_glyphs:>8}"
    )


if __name__ == "__main__":
    main()
