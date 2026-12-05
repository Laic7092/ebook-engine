"""中文基准语料的字符集与正文。

`make_zh_novel.py` 造书、`make_zh_font.py` 裁字体，两边必须用**同一份**字符集：
书里出现的每个字都要在子集字体里有字形，否则测到的冷光栅成本会虚低（缺字
只会画一个 .notdef 方框）。

语料分两类，基准各取一章：
- 正文（`STORY`）：真实中文散文，用字集中，接近“读一本小说”的分布；
- 密集（`dense`）：按码位跨区抽 1000 多个字轮转排布，一页里几乎没有重复字形，
  这是中文冷光栅的**上界**（真实小说一页约 250 个不同字，这里 600 多）。
"""

import functools

# 中文标点：断行、避头尾、标点挤压都靠它们，不能省。
PUNCT = "，。！？、；：“”‘’（）《》〈〉…—·「」『』【】"

ASCII = "".join(chr(c) for c in range(0x20, 0x7F))

STORY = [
    "冬天的路很长，只有走近的人才看得见脚印。她沿着山脊往上走，天色一点一点暗下来。",
    "山谷里铺着一层薄雪，河在雪下面慢慢地流。她把背包放下，拉起衣领，静静地听着。风很小，只有冰在树上碎裂的声音。",
    "那盏灯她已经带了十一天。灯是旧的，黄铜，一边凹下去，玻璃上蒙着烟灰。它原本属于她父亲，他守着东边的码头守了三十年。码头关了以后，他把灯带回家，放在炉子上方的架子上，再也没有点过。",
    "现在灯挂在她腰上，冷的，安静。她不知道它还能不能亮起来。她只知道那封信里写了它的名字。",
    "“把灯带来，在开春之前。门会开着，但楼梯是黑的。”",
    "她把这句话读了太多遍，纸在折痕处已经软了。落款只有一个字母。",
    "楼梯是黑的，这一点信上没有说谎。她扶着墙往上走，手指碰到的地方都是冷的石头。",
    "上面有一扇门，门缝里透出一点光。她把灯举起来，灯是灭的，黑暗里只有它黄铜的轮廓。",
    "她数了一段台阶，停下来听。有人在楼上走，很慢，像是怕吵醒什么。",
]


@functools.lru_cache(maxsize=None)
def hanzi(count=1200):
    """按码位跨区抽样取汉字。

    不用“常用字表”：字表本身是个会过期的外部依赖，而这里要的是**轮廓复杂度
    分布**（笔画多、活动边多）。隔位抽样比取前 N 个常用字更接近一本书的真实
    用字分布，而且完全确定。
    """
    pool = []
    for cp in range(0x4E00, 0x9FA5):
        ch = chr(cp)
        try:
            ch.encode("gb2312")
        except UnicodeEncodeError:
            continue
        pool.append(ch)
    # 从 1/4 处起隔 4 个抽 1 个：偏开最常见的码位段，笔画更复杂一些。
    start = len(pool) // 4
    return "".join(pool[start::4][:count])


def charset():
    """基准书里用到的全部字符（含正文用字、标点、ASCII）。"""
    seen = []
    for ch in hanzi() + PUNCT + ASCII + "".join(STORY):
        if ch not in seen:
            seen.append(ch)
    return "".join(seen)


def dense(count):
    """确定性稠密正文：字池轮转 + 标点，几乎没有重复字。"""
    pool = hanzi()
    out = []
    piece = 0
    while len(out) < count:
        for i in range(0, len(pool), 11):
            out.append(pool[piece % len(pool) :][:11])
            piece += 11
            out.append("，" if piece % 33 else "。")
            if len("".join(out)) >= count:
                break
    text = "".join(out)
    return text[:count]


def story(count):
    """把正文段落铺到约 `count` 字，段间保留换行。"""
    out = []
    total = 0
    i = 0
    while total < count:
        para = STORY[i % len(STORY)]
        out.append(para)
        total += len(para) + 1
        i += 1
    return "\n".join(out)
