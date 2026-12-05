"""把系统里的中文字体裁成基准用的子集字体。

为什么是子集：完整中文字体 5–16 MB，入库不合适；而基准只用到 `zh_chars` 里的
一千多个字。裁出来的 `fixtures/font/zh.ttf` 几百 KB，字形轮廓完全不变（子集
只删字形，不改坐标系/指令），所以光栅成本与完整字体一致。

来源字体：文泉驿微米黑（Apache-2.0 or GPL-3+ with font exception），
见 `fixtures/font/NOTICE-zh.md`。换字体不会破坏基准的可比性——基准的绝对
数字本来就跟字体绑定，`norm` 只约掉机器差异。
"""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from zh_chars import charset  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "fixtures/font/zh.ttf")

# 按顺序找一个能用的源字体；`ZH_FONT_SRC` 可以覆盖。
SOURCES = [
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/System/Library/Fonts/PingFang.ttc",
]


def source():
    env = os.environ.get("ZH_FONT_SRC")
    if env:
        return env
    for path in SOURCES:
        if os.path.exists(path):
            return path
    return None


def main():
    src = source()
    if src is None:
        print("skip zh.ttf: 找不到中文字体（设 ZH_FONT_SRC 指定）", file=sys.stderr)
        return 1

    from fontTools import subset
    from fontTools.ttLib import TTFont

    chars = charset()
    font = TTFont(src, fontNumber=0)
    opts = subset.Options()
    # 保留 name/OS2/post：度量、字体族名、行高都参与排版，删了就不是同一份字体了。
    opts.name_IDs = ["*"]
    opts.name_languages = ["*"]
    opts.notdef_outline = True
    opts.recalc_bounds = True
    opts.glyph_names = False
    opts.drop_tables = []
    sub = subset.Subsetter(options=opts)
    sub.populate(unicodes=[ord(ch) for ch in chars])
    sub.subset(font)
    font.save(OUT)
    size = os.path.getsize(OUT)
    print(
        f"zh.ttf: {len(chars)} chars from {os.path.basename(src)} -> {size // 1024} KB",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
