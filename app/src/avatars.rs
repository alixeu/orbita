use gpui::RenderImage;
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

const TILE: u32 = 128;
const COLUMNS: u32 = 18;

// Row-major order in people.webp. library.json stores indices, so append only.
const FACES: &[&str] = &[
    "星野日向",
    "姬坂乃爱",
    "白咲花",
    "小之森夏音",
    "星野宫子",
    "种村小依",
    "希德·卡盖诺",
    "阿蕾克西雅",
    "克蕾娅",
    "戴尔塔",
    "阿尔法",
    "贝塔",
    "抚子 · 夜晚",
    "凛 · 夜晚",
    "千明 · 夜晚",
    "葵 · 夜晚",
    "惠那 · 夜晚",
    "竹轮 · 夜晚",
    "新海天",
    "九条都",
    "结城希亚",
    "香坂春风",
    "幽灵",
    "索菲缇娅",
    "千早爱音",
    "长崎素世",
    "高松灯",
    "要乐奈",
    "椎名立希",
    "丰川祥子",
    "蕾姆",
    "碧翠丝",
    "拉姆",
    "爱蜜莉雅",
    "艾姬多娜",
    "奥托",
    "菜月昴",
    "莱因哈鲁特",
    "菲鲁特",
    "菲利斯",
    "牧濑红莉栖",
    "冈部伦太郎",
    "阿万音铃羽",
    "桥田至",
    "椎名真由理",
    "后藤一里",
    "山田凉",
    "伊地知虹夏",
    "广井菊里",
    "喜多郁代",
    "伊地知星歌",
    "洛琪希",
    "艾莉丝",
    "希露菲",
    "瑞杰路德",
    "鲁迪乌斯",
    "塞妮丝",
    "扎诺巴",
    "奥尔斯帝德",
    "长野原美绪",
    "东云名乃",
    "相生祐子",
    "博士",
    "水上麻衣",
    "阪本先生",
    "安中榛名",
    "立花美里",
    "樱井老师",
    "笹原幸治郎",
    "娜娜奇",
    "奥森",
    "雷古",
    "普鲁修卡",
    "马璐璐库",
    "常陆茉子",
    "四季夏目",
    "绫地宁宁",
    "丛雨",
    "在原七海",
    "朝武芳乃",
    "明月栞那",
    "因幡巡",
    "三司绫濑",
    "谷风天音",
    "小鸟游星野",
    "空崎日奈",
    "圣园未花",
    "天童凯伊",
    "鬼方佳代子",
    "早濑优香",
    "天童爱丽丝",
    "陆八魔阿露",
    "杏山和纱",
    "调月莉音",
    "东润也",
    "恰比",
    "云母坂茉莉奈",
    "章鱼哔",
    "久世静",
    "东直树",
    "古都吹寿子",
    "陆奥小麻吕",
    "照井有栖",
    "狐冢稻穗",
    "尾鸟绽",
    "平冢敏深",
    "水之江梅",
    "萩生虎丸",
    "凤条鹰香",
    "蛇目和迩",
    "久世光希",
    "古都吹真幸",
    "玛娜米亚",
    "芙莉莲",
    "辛美尔",
    "修塔尔克",
    "菲伦",
    "梅特蒂",
    "宝箱怪",
    "盖纳乌",
    "尤贝尔",
    "赞因",
    "芙拉梅",
    "八奈见杏菜",
    "马剃天爱星",
    "志喜屋梦子",
    "烧盐柠檬",
    "温水佳树",
    "小鞠知花",
    "白玉莉子",
    "朝云千早",
    "放虎原云雀",
    "权藤亚沙美",
    "院田唐音",
    "好本静",
    "药膳屋久",
    "原贺胡桃",
    "毛樽井亚爱子衣",
    "荣逢凪乃",
    "花园羽香里",
    "爱城恋太郎",
    "须藤育",
    "铭户芽衣",
    "明浦路司",
    "结束祈",
    "鴗鸟理凰",
    "狼嵜光",
    "鹿本铃",
    "夜鹰纯",
    "阿尼亚",
    "洛伊德",
    "约尔",
    "邦德",
    "达米安",
    "贝姬",
    "琴寄文乃",
    "片桐奈奈濑",
    "冷泉院桐香",
    "女部田郁子",
    "渡会雏见",
    "橘麻沙音",
    "怜罠卿",
    "蕾兹",
    "梅莉夏",
    "希普诺艾",
    "梅塔蒙瓦姆",
    "夏莉",
    "樱岛麻衣",
    "牧之原翔子",
    "双叶理央",
    "梓川枫",
    "梓川咲太",
    "古贺朋绘",
    "白",
    "休比",
    "吉普莉尔",
    "史蒂芬妮·多拉",
    "空",
    "初濑伊纲",
    "花菱遥香",
    "绪山真寻",
    "绪山哨",
    "穗月椛",
    "室崎美夜",
    "樱花朝日",
    "穗月枫",
    "飞鸟凑",
    "椿原米拉",
    "西园寺风莉",
    "犬吠埼绫",
    "大垣日向",
    "夏树海夕里",
    "朝露砂夜子",
    "司城杏莉",
    "仓敷丽华",
    "神野堇",
    "宫岛椿",
    "月冈三朝",
    "井河浅葱",
    "伊达黎子",
    "贵船柚子",
    "高代槙生",
    "田汲朝",
    "楢绘美里",
    "笠町信吾",
    "高代实里",
    "森本千世",
    "妹子",
    "尼古喵喵",
    "关西猫",
    "写作猫",
    "酒精猫",
    "嗑药猫",
    "戏弄喵喵",
    "佐藤静江",
    "黄前久美子",
    "高坂丽奈",
    "铠冢霙",
    "久石奏",
    "中川夏纪",
    "伞木希美",
    "田中明日香",
    "吉川优子",
    "中世古香织",
    "黑江真由",
    "福贺久留美",
    "高根康子",
    "小金萌智子",
    "山师芽吹",
    "福贺梢",
    "福贺郁夫",
    "秋山澪",
    "平泽唯",
    "中野梓",
    "琴吹紬",
    "田井中律",
    "平泽忧",
    "安和昴",
    "井芹仁菜",
    "河原木桃香",
    "海老冢智",
    "卢帕",
    "雏",
    "蕾塞",
    "玛奇玛",
    "帕瓦",
    "东山小红",
    "早川秋",
    "姬野",
    "灶门祢豆子",
    "胡蝶忍",
    "栗花落香奈乎",
    "灶门炭治郎",
    "甘露寺蜜璃",
    "富冈义勇",
    "我妻善逸",
    "炼狱杏寿郎",
    "濑名紫阳花",
    "甘织玲奈子",
    "小柳香穗",
    "琴纱月",
    "王冢真唯",
    "甘织遥奈",
    "柊宇天那",
    "阿良河基维",
    "水神小夜",
    "杜乃可莉丝",
    "天川薰子",
    "枫",
    "铃",
];

pub const COUNT: usize = FACES.len();

pub fn name(index: usize) -> &'static str {
    FACES[index]
}

pub(crate) fn decode_bgra(bytes: &[u8]) -> image::RgbaImage {
    let mut pixels = image::load_from_memory(bytes)
        .expect("invalid embedded image")
        .into_rgba8();
    // GPUI expects BGRA pixels.
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    pixels
}

pub(crate) const KURISU: usize = 40;
pub(crate) const OKABE: usize = 41;
pub(crate) const CAST: [usize; 8] = [244, 46, 150, 151, 247, 113, KURISU, OKABE];

struct InkPortrait {
    bust: Arc<RenderImage>,
    face: Arc<RenderImage>,
    silhouette: OnceLock<Arc<RenderImage>>,
}

fn ink(index: usize) -> Option<&'static InkPortrait> {
    static CACHE: [OnceLock<InkPortrait>; CAST.len()] = [const { OnceLock::new() }; CAST.len()];
    let slot = CAST.iter().position(|&id| id == index)?;
    Some(CACHE[slot].get_or_init(|| {
        // Top-left corner of each 66% square crop, in percent of the canvas.
        let (bytes, x, y): (&[u8], u32, u32) = match index {
            244 => (include_bytes!("../assets/ink/makima.png"), 23, 0),
            46 => (include_bytes!("../assets/ink/ryo.png"), 20, 0),
            150 => (include_bytes!("../assets/ink/loid.png"), 14, 0),
            151 => (include_bytes!("../assets/ink/yor.png"), 17, 0),
            247 => (include_bytes!("../assets/ink/aki.png"), 19, 5),
            113 => (include_bytes!("../assets/ink/frieren.png"), 23, 0),
            KURISU => (include_bytes!("../assets/ink/kurisu.png"), 25, 14),
            OKABE => (include_bytes!("../assets/ink/okabe.png"), 19, 2),
            _ => unreachable!("every cast member has ink art"),
        };
        let pixels = decode_bgra(bytes);
        let ground = if index == OKABE {
            [48, 32, 229, 255]
        } else {
            [216, 237, 248, 255]
        };
        let width = pixels.width();
        let side = width * 66 / 100;
        let crop = image::imageops::crop_imm(&pixels, width * x / 100, width * y / 100, side, side);
        let mut face = image::RgbaImage::from_pixel(side, side, image::Rgba(ground));
        image::imageops::overlay(&mut face, &*crop, 0, 0);
        let tile =
            image::imageops::resize(&face, TILE, TILE, image::imageops::FilterType::Triangle);
        InkPortrait {
            bust: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
            face: Arc::new(RenderImage::new([image::Frame::new(tile)])),
            silhouette: OnceLock::new(),
        }
    }))
}

pub(crate) fn bust(okabe: bool) -> Arc<RenderImage> {
    cast_bust(if okabe { OKABE } else { KURISU }).expect("cover has ink art")
}

pub(crate) fn silhouette(okabe: bool) -> Arc<RenderImage> {
    cast_shadow(if okabe { OKABE } else { KURISU }).expect("cover has ink art")
}

pub(crate) fn cast_bust(index: usize) -> Option<Arc<RenderImage>> {
    Some(ink(index)?.bust.clone())
}

pub(crate) fn cast_shadow(index: usize) -> Option<Arc<RenderImage>> {
    let art = ink(index)?;
    let shadow = art.silhouette.get_or_init(|| {
        let size = art.bust.size(0);
        let source = art.bust.as_bytes(0).expect("bust has one frame");
        let mut pixels = image::RgbaImage::new(size.width.into(), size.height.into());
        for (pixel, bgra) in pixels.pixels_mut().zip(source.as_chunks::<4>().0) {
            pixel[3] = bgra[3];
        }
        Arc::new(RenderImage::new([image::Frame::new(pixels)]))
    });
    Some(shadow.clone())
}

pub(crate) fn ink_portrait(index: usize) -> Option<Arc<RenderImage>> {
    Some(ink(index)?.face.clone())
}

pub(crate) fn portrait(index: usize) -> Option<Arc<RenderImage>> {
    static PORTRAITS: OnceLock<Vec<Arc<RenderImage>>> = OnceLock::new();
    if index >= COUNT {
        return None;
    }
    let portraits = PORTRAITS.get_or_init(|| {
        let sheet = decode_bgra(include_bytes!("../assets/avatars/people.webp"));
        (0..COUNT as u32)
            .map(|i| {
                let x = i % COLUMNS * TILE;
                let y = i / COLUMNS * TILE;
                let tile = image::imageops::crop_imm(&sheet, x, y, TILE, TILE).to_image();
                Arc::new(RenderImage::new([image::Frame::new(tile)]))
            })
            .collect()
    });
    portraits.get(index).cloned()
}

pub fn pick(used: impl Iterator<Item = usize>, current: Option<usize>) -> usize {
    let mut available = [true; COUNT];
    for i in used.filter(|&i| i < COUNT) {
        available[i] = false;
    }
    let mut choices = (0..COUNT)
        .filter(|&i| available[i] && Some(i) != current)
        .collect::<Vec<_>>();
    if choices.is_empty() {
        choices.extend((0..COUNT).filter(|&i| Some(i) != current));
    }
    choices[Uuid::new_v4().as_u128() as usize % choices.len()]
}
