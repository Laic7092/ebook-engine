"""生成中文基准书 `fixtures/zh-novel.epub`。

和 `zh.epub`（2 KB 的冒烟书）分开：那本只验证“能打开、能解析”，这本要有
真实的规模——8 章、每章约 7 千字、一页几百个不同汉字。

- 第 1 章：散文正文（真实用字分布）；
- 第 2–8 章：稠密语料（一页几乎无重复字形），中文冷光栅的上界。

版式与 `en.epub` 对齐（19px / 1.62 行高 / 两端对齐），这样 `meso/zh` 与
`meso/en` 的排版阶段可以横向比。
"""

import os
import zipfile

from zh_chars import dense, story

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "fixtures/zh-novel.epub")

CSS = """@charset "utf-8";
body { font-size: 19px; line-height: 1.62; color: #20242a; margin: 0 18px; }
h1 { font-size: 1.9em; text-align: center; margin: 1.1em 0 1.25em; color: #243447; }
p { text-indent: 2em; margin: 0 0 0.62em; text-align: justify; }
"""

CONTAINER = """<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"""

CHAPTER_CHARS = 7000
CHAPTERS = 8


def chapter_html(title, paras):
    body = "\n".join(f"<p>{p}</p>" for p in paras)
    return f"""<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>{title}</title><link rel="stylesheet" type="text/css" href="style.css"/></head>
<body>
<h1>{title}</h1>
{body}
</body>
</html>
"""


def paragraphs(text, size=140):
    """按句末标点切成自然段，别把整章塞进一个 <p>。"""
    out, buf = [], ""
    for ch in text:
        buf += ch
        if ch in "。！？" and len(buf) >= size:
            out.append(buf.strip())
            buf = ""
    if buf.strip():
        out.append(buf.strip())
    return out


def main():
    titles = ["第一章 雪夜", "第二章 楼梯"] + [f"第{i}章 稠密" for i in range(3, CHAPTERS + 1)]
    pages = []
    pages.append(chapter_html(titles[0], paragraphs(story(CHAPTER_CHARS))))
    for index in range(1, CHAPTERS):
        pages.append(
            chapter_html(titles[index], paragraphs(dense(CHAPTER_CHARS)))
        )

    manifest = ['<item id="css" href="style.css" media-type="text/css"/>']
    spine = []
    for index in range(CHAPTERS):
        manifest.append(
            f'<item id="c{index}" href="c{index}.xhtml" media-type="application/xhtml+xml"/>'
        )
        spine.append(f'<itemref idref="c{index}"/>')
    opf = f"""<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:title>雪夜</dc:title><dc:identifier id="id">zh-novel</dc:identifier><dc:language>zh-Hans</dc:language>
</metadata>
<manifest>{''.join(manifest)}</manifest>
<spine>{''.join(spine)}</spine>
</package>"""

    with zipfile.ZipFile(OUT, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("mimetype", "application/epub+zip", zipfile.ZIP_STORED)
        archive.writestr("META-INF/container.xml", CONTAINER)
        archive.writestr("OEBPS/content.opf", opf)
        archive.writestr("OEBPS/style.css", CSS)
        for index, page in enumerate(pages):
            archive.writestr(f"OEBPS/c{index}.xhtml", page)
    print(f"zh-novel.epub: {os.path.getsize(OUT) // 1024} KB, {CHAPTERS} chapters")


if __name__ == "__main__":
    main()
