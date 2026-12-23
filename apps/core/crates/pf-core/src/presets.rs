//! 出厂视频源预设库（P8）
//!
//! 数据来源：公开社区流传的采集站接口清单（mac-cms 汇总页、MoonTV/LunaTV 公共配置等），
//! 已在本机逐个实测两道门槛 —— `?ac=list&pg=1` 返回 JSON 且 `?ac=detail&wd=` 真实搜得到片子
//! 并带 m3u8 播放地址；仅保留非成人向站点。域名随时可能失效，因此：
//!  - 新装用户导入整份预设。
//!  - 老用户启动新版时补充本版新增项，也可在「源站」手动同步预设。
//!
//! 维护约定：只增删「实测可用」的行；`PRESET_VERSION` 随表变化递增。
//! 已知剔除：飘零资源（p2100.net，curl 可用但 rustls 握手被拒）、卧龙/天涯/索尼
//! （域名出售 / 禁搜索 / CF 拦截）、豆瓣与茅台（API 禁关键词搜索）。
//! 2026-12-23 新增 V4：来自 GitHub 社区清单（MoonTV/LibreTV 聚合配置等）经实测
//! 搜索可用、首/中/末集 m3u8 无拼接广告分片（按断点 + 异路径分片判定）的源，
//! 显示名统一带「无广」标注。

/// 预设库版本（表内容变化时 +1，便于前端提示「有新版预设」）
pub const PRESET_VERSION: u32 = 5;

/// 旧版标注文本（V4 写入的显示名）；V5 起统一精简为 [`NEW_AD_LABEL`]
pub const OLD_AD_LABEL: &str = "（无插播广告）";
/// 无插播广告源站的显示名标注
pub const NEW_AD_LABEL: &str = "（无广）";

/// (显示名, MacCMS V10 采集接口)
///
/// 排序按实测搜索命中量与延迟综合，靠前更适合作为主力源。
const ORIGINAL_PRESETS: &[(&str, &str)] = &[
    ("非凡资源", "https://cj.ffzyapi.com/api.php/provide/vod"),
    ("暴风资源", "https://bfzyapi.com/api.php/provide/vod"),
    ("极速资源", "https://jszyapi.com/api.php/provide/vod"),
    ("光速资源", "https://api.guangsuapi.com/api.php/provide/vod"),
    ("红牛资源", "https://www.hongniuzy2.com/api.php/provide/vod"),
    ("豪华资源", "https://hhzyapi.com/api.php/provide/vod"),
    ("无尽资源", "https://api.wujinapi.com/api.php/provide/vod"),
    ("速播资源", "https://subocaiji.com/api.php/provide/vod"),
    ("金鹰点播", "https://jyzyapi.com/provide/vod/from/jinyingyun/at/json"),
    ("电影天堂资源", "http://caiji.dyttzyapi.com/api.php/provide/vod"),
    ("最大资源", "https://api.zuidapi.com/api.php/provide/vod"),
    ("量子资源", "http://cj.lziapi.com/api.php/provide/vod"),
    ("魔都资源", "https://caiji.moduapi.cc/api.php/provide/vod"),
    ("360资源", "https://360zy.com/api.php/provide/vod"),
    ("U酷影视", "https://api.ukuapi88.com/api.php/provide/vod"),
    ("百度资源", "https://api.apibdzy.com/api.php/provide/vod"),
    ("爱奇艺资源", "https://iqiyizyapi.com/api.php/provide/vod"),
    ("猫眼资源", "https://api.maoyanapi.top/api.php/provide/vod"),
];

/// 2026-12-04 验证了列表、片名搜索和 M3U8 分片响应。广告按片抽查。
pub const V3_ADDITIONS: &[(&str, &str)] = &[
    ("厂长资源", "https://api.changzhang.tv/api.php/provide/vod/from/changzhangm3u8"),
    ("如意资源", "https://cj.rytvapi.com/api.php/provide/vod/from/rym3u8"),
];

/// 2026-12-23 GitHub 社区清单实测：可关键词搜索，且首/中/末集 m3u8 无插播广告分片。
/// 显示名统一带「（无广）」标注（仅标注 m3u8 级拼接广告，不含水印/角标）。
pub const V4_ADDITIONS: &[(&str, &str)] = &[
    ("优质资源（无广）", "https://api.yzzy-api.com/inc/apijson.php"),
    ("非凡1号（无广）", "http://ffzy1.tv/api.php/provide/vod"),
    ("ITV09资源（无广）", "https://dd.jzcbed.xyz/api.php/provide/vod"),
    ("电影天堂5号（无广）", "http://dyttzy5.tv/api.php/provide/vod"),
    ("JJ资源（无广）", "http://caiji.jjzyapi.com/api.php/provide/vod"),
    ("西瓜资源（无广）", "https://caiji.xgzyapi.com/api.php/provide/vod"),
    ("新浪资源（无广）", "https://api.xinlangapi.com/xinlangapi.php/provide/vod"),
    ("虎牙资源（无广）", "https://www.huyaapi.com/api.php/provide/vod"),
    ("红牛3号（无广）", "https://www.hongniuzy3.com/api.php/provide/vod"),
    ("极速2号（无广）", "http://www.jisuziyuan.com/api.php/provide/vod"),
];

pub fn all() -> impl Iterator<Item = (&'static str, &'static str)> {
    ORIGINAL_PRESETS
        .iter()
        .chain(V3_ADDITIONS)
        .chain(V4_ADDITIONS)
        .copied()
}

/// 老用户从 `version` 升级到最新版时应补的增量（按版本逐档累加）
pub fn additions_since(version: u32) -> Vec<(&'static str, &'static str)> {
    let mut out = Vec::new();
    if version < 3 {
        out.extend(V3_ADDITIONS.iter().copied());
    }
    if version < 4 {
        out.extend(V4_ADDITIONS.iter().copied());
    }
    // V5 仅调整 V4 源站的显示名标注（由 OLD_AD_LABEL → NEW_AD_LABEL），无新增项
    out
}
