# 中文基准字体：来源与许可

`zh.ttf` 是 `make_zh_font.py` 从系统中文字体裁出的子集（只保留 `zh_chars.py`
里的字符集，不含其它字形）。轮廓、度量、`head/hhea/OS2/post` 都原样保留，
所以光栅化成本与完整字体一致。

- 上游：**WenQuanYi Micro Hei 文泉驿微米黑** 0.2.0-beta
  <https://downloads.sourceforge.net/project/wqy/wqy-microhei/>
- 版权：2008–2009 The WenQuanYi Project Board of Trustees / Qianqian Fang /
  mozbug；基于 Google Droid Sans Fallback（2006–2008 Google Corporation,
  Steve Matteson / Ascender Corp.）；部分 CJK 标点来自 Ume-Font。
- 许可：**Apache-2.0** 或 GPL-3+ with Font exception（二选一，本仓库按
  Apache-2.0 使用）。见上游 `LICENSE` / `NOTICE`。

重建：`python3 fixtures/make_zh_font.py`（需要 `pip install fonttools`；
`ZH_FONT_SRC=/path/to/font.ttc` 可换源字体，重建后基准的历史数字不再可比）。
